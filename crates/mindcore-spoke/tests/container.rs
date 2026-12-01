//! The container view is a function of the canonical path and the visible child versions
//! (`derived-views-and-review.md` §2.1, §2.2).
//!
//! Each case moves exactly one fact of the store — a child added, a child moved, a child's version
//! advanced — and reads the derivation again, because that is the claim: nothing here is stored, so
//! the heads alone decide the set, the metadata and the summary. Each negative case names the
//! mutation that breaks it.

use std::sync::Arc;

use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion, StageRequest};
use mindcore_spoke::entry::container::{derive, Constraint};
use mindcore_spoke::entry::TenantRepos;
use mindcore_sqlite::TenantAuthorities;
use spoke_operations::SpokeResult;
use tempfile::TempDir;

const COLLECTION: &str = "mind_wren";
const CONTAINER: &str = "spec";

struct Fixture {
    _temp: TempDir,
    store: Arc<GitDocumentStore>,
}

async fn fixture() -> Fixture {
    let temp = TempDir::new().expect("a private temporary root");
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(temp.path().join("root")).await,
        "the authority root",
    ));
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let store = expect_ok(repos.for_tenant("acme").await, "acme's store");
    Fixture { _temp: temp, store }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn document(entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: COLLECTION.to_string(),
        entry_id: entry_id.to_string(),
    }
}

/// A canonical document declared at `path`, with a `kind` and a `tags` list.
fn bytes(path: &str, kind: &str, body: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: {path}\nsummary: Container fixture\nkind: {kind}\ntags: retention, audit\n---\n\n\
         # Container Fixture\n\n\
         ## Body {{#body kind=note}}\n\n{body}\n"
    )
    .into_bytes()
}

/// Publishes the next version of `entry_id`, staged at the storage tree path `storage_path` and
/// carrying `bytes`, which declare the document's canonical path. The two spellings need not agree:
/// the store does not compile, so a case can stage a version whose declared path differs from its
/// tree path and prove which one the derivation reads.
async fn publish(fixture: &Fixture, entry_id: &str, storage_path: &str, bytes: &[u8]) -> u64 {
    let attempt = fixture.store.begin_attempt().await.expect("a live attempt");
    let expected_base = fixture
        .store
        .head(&document(entry_id))
        .await
        .expect("the head")
        .map(|head| head.version);
    let candidate = fixture
        .store
        .stage(StageRequest {
            document: &document(entry_id),
            path: storage_path,
            bytes,
            expected_base,
            attempt: &attempt,
        })
        .await
        .expect("the staged candidate");
    fixture
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the published version")
        .version
}

/// Derives the container over one version of each named document.
async fn derive_over(
    fixture: &Fixture,
    named: &[(DocumentRef, u64)],
) -> mindcore_spoke::entry::container::Derivation {
    let visible = named
        .iter()
        .map(|(document, version)| DocumentVersion {
            document: document.clone(),
            version: *version,
        })
        .collect::<Vec<_>>();
    expect_ok(
        derive(&fixture.store, CONTAINER, &visible).await,
        "the container derivation",
    )
}

/// A path with two visible children derives both, with their versions, and no third: a sibling
/// container's child and a grandchild are not this container's children.
#[tokio::test]
async fn a_path_with_two_visible_children_derives_both_and_no_third() {
    let fixture = fixture().await;
    let alpha = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "alpha"),
    )
    .await;
    let beta = publish(
        &fixture,
        "spec.beta",
        "spec/spec.beta",
        &bytes("spec/spec.beta", "policy", "beta"),
    )
    .await;
    let gamma = publish(
        &fixture,
        "other.gamma",
        "other/other.gamma",
        &bytes("other/other.gamma", "policy", "gamma"),
    )
    .await;
    let inner = publish(
        &fixture,
        "spec.inner",
        "spec/inner/spec.inner",
        &bytes("spec/inner/spec.inner", "policy", "inner"),
    )
    .await;

    let derived = derive_over(
        &fixture,
        &[
            (document("spec.alpha"), alpha),
            (document("spec.beta"), beta),
            (document("other.gamma"), gamma),
            (document("spec.inner"), inner),
        ],
    )
    .await;

    // Mutation: a child selected by anything but its declared path under the container would add a
    // third member or lose one here.
    assert_eq!(
        derived
            .children
            .iter()
            .map(|child| (child.document.entry_id.as_str(), child.version))
            .collect::<Vec<_>>(),
        [("spec.alpha", alpha), ("spec.beta", beta)],
        "exactly the two documents one segment below spec"
    );
    assert_eq!(derived.children[0].path, "spec/spec.alpha");
    assert_eq!(derived.metadata.name, "spec");
}

/// A child that moves out of the path disappears from the set: the declared path of the new version,
/// not the entry id, places the document.
#[tokio::test]
async fn a_child_that_moves_out_of_the_path_leaves_the_set() {
    let fixture = fixture().await;
    let v1 = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "first"),
    )
    .await;
    let before = derive_over(&fixture, &[(document("spec.alpha"), v1)]).await;
    assert_eq!(before.children.len(), 1, "the child is under spec");

    let v2 = publish(
        &fixture,
        "spec.alpha",
        "other/spec.alpha",
        &bytes("other/spec.alpha", "policy", "moved"),
    )
    .await;
    let after = derive_over(&fixture, &[(document("spec.alpha"), v2)]).await;
    // Mutation: selecting by entry id — which still reads spec.alpha — would keep the child in
    // spec's set and fail the emptiness assertion here. The storage tree path is exercised by
    // `a_moved_child_rebuilds_its_new_container_from_the_heads`, which stages one that differs.
    assert!(
        after.children.is_empty(),
        "the moved version declares another container's child: {}",
        after.summary
    );
}

/// The gate's scenario, end to end: two children declare one kind, one child moves, the heads are
/// re-read fresh from the store, and the derivation answers again — the moved child gone from its
/// old container and present under its new one with the same declaration, with nothing stored to
/// recreate.
///
/// The move stages a storage tree path that differs from the declared canonical path, so a
/// derivation that reads either spelling instead of the version's declared metadata fails here.
#[tokio::test]
async fn a_moved_child_rebuilds_its_new_container_from_the_heads() {
    let fixture = fixture().await;
    let alpha = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "alpha"),
    )
    .await;
    let beta = publish(
        &fixture,
        "spec.beta",
        "spec/spec.beta",
        &bytes("spec/spec.beta", "policy", "beta"),
    )
    .await;
    let before = derive_over(
        &fixture,
        &[
            (document("spec.alpha"), alpha),
            (document("spec.beta"), beta),
        ],
    )
    .await;
    assert_eq!(
        before.constraints,
        vec![Constraint::Agreed {
            key: "kind".to_string(),
            value: "policy".to_string(),
            documents: vec![document("spec.alpha"), document("spec.beta")],
        }],
        "both children declare one constraint"
    );

    // The move: version 2 is staged at a tree path outside `spec` while its bytes declare
    // `other/spec.alpha` — a folder move with no folder descriptor anywhere.
    let moved = publish(
        &fixture,
        "spec.alpha",
        "moved-tree/spec.alpha",
        &bytes("other/spec.alpha", "policy", "alpha"),
    )
    .await;

    // Rebuild from the heads: the head inventory is read fresh and no version handle from the
    // derivation above survives into this call.
    let heads: Vec<DocumentVersion> = fixture
        .store
        .heads(COLLECTION)
        .expect("the head inventory")
        .into_iter()
        .filter(|head| !head.deleted)
        .map(|head| DocumentVersion {
            document: head.document,
            version: head.version,
        })
        .collect();

    let spec_after = expect_ok(
        derive(&fixture.store, "spec", &heads).await,
        "the rebuilt spec container",
    );
    assert_eq!(spec_after.metadata.path, "spec");
    assert_eq!(
        spec_after
            .children
            .iter()
            .map(|child| (child.document.entry_id.as_str(), child.version))
            .collect::<Vec<_>>(),
        [("spec.beta", beta)],
        "the moved child left spec and the child that stayed is still there"
    );
    assert_eq!(
        spec_after.constraints,
        vec![Constraint::Agreed {
            key: "kind".to_string(),
            value: "policy".to_string(),
            documents: vec![document("spec.beta")],
        }],
        "spec's constraint is rebuilt from the staying child's declaration alone"
    );

    let other_after = expect_ok(
        derive(&fixture.store, "other", &heads).await,
        "the rebuilt other container",
    );
    assert_eq!(other_after.metadata.path, "other");
    assert_eq!(
        other_after
            .children
            .iter()
            .map(|child| (child.document.entry_id.as_str(), child.version))
            .collect::<Vec<_>>(),
        [("spec.alpha", moved)],
        "the moved child is rebuilt under its new container at its new declared path"
    );
    assert_eq!(
        other_after.constraints,
        vec![Constraint::Agreed {
            key: "kind".to_string(),
            value: "policy".to_string(),
            documents: vec![document("spec.alpha")],
        }],
        "the moved child carries its declaration into its new container"
    );
}

/// A child whose version changes changes the derived summary.
#[tokio::test]
async fn a_child_version_change_changes_the_derived_summary() {
    let fixture = fixture().await;
    let v1 = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "first"),
    )
    .await;
    let before = derive_over(&fixture, &[(document("spec.alpha"), v1)]).await;
    let v2 = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "second"),
    )
    .await;
    let after = derive_over(&fixture, &[(document("spec.alpha"), v2)]).await;
    assert_ne!(before.summary, after.summary);
    assert!(before.summary.contains(&format!("spec.alpha@{v1}")));
    assert!(after.summary.contains(&format!("spec.alpha@{v2}")));
}

/// Two children declaring the same constraint collapse to one entry; two declaring contradictory
/// ones are reported as a conflict rather than silently picking one.
#[tokio::test]
async fn the_same_declaration_collapses_and_two_kinds_are_a_conflict() {
    let fixture = fixture().await;
    let alpha = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "alpha"),
    )
    .await;
    let beta = publish(
        &fixture,
        "spec.beta",
        "spec/spec.beta",
        &bytes("spec/spec.beta", "policy", "beta"),
    )
    .await;
    let agreed = derive_over(
        &fixture,
        &[
            (document("spec.alpha"), alpha),
            (document("spec.beta"), beta),
        ],
    )
    .await;
    assert_eq!(
        agreed.constraints,
        vec![Constraint::Agreed {
            key: "kind".to_string(),
            value: "policy".to_string(),
            documents: vec![document("spec.alpha"), document("spec.beta")],
        }],
        "one entry for the declaration both children make"
    );

    let moved = publish(
        &fixture,
        "spec.beta",
        "spec/spec.beta",
        &bytes("spec/spec.beta", "note", "beta"),
    )
    .await;
    let conflicted = derive_over(
        &fixture,
        &[
            (document("spec.alpha"), alpha),
            (document("spec.beta"), moved),
        ],
    )
    .await;
    // Mutation: resolving the conflict by picking one child's kind would answer Agreed here.
    let Constraint::Conflicted { key, values } = &conflicted.constraints[0] else {
        panic!("a mixed set is a conflict, not one child's declaration");
    };
    assert_eq!(key, "kind");
    assert_eq!(values.len(), 2, "both declared values are named");
    assert_eq!(
        values["policy"],
        vec![document("spec.alpha")],
        "each value carries the children that declare it"
    );
    assert!(conflicted.summary.contains("conflicts kind"));
}

/// A rebuild from the heads reproduces the same path and constraints with no folder descriptor:
/// deriving twice over the same named versions answers twice the same.
#[tokio::test]
async fn deriving_twice_over_the_same_heads_answers_the_same() {
    let fixture = fixture().await;
    let alpha = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "alpha"),
    )
    .await;
    let beta = publish(
        &fixture,
        "spec.beta",
        "spec/spec.beta",
        &bytes("spec/spec.beta", "policy", "beta"),
    )
    .await;
    let named = vec![
        (document("spec.alpha"), alpha),
        (document("spec.beta"), beta),
    ];
    let first = derive_over(&fixture, &named).await;
    let second = derive_over(&fixture, &named).await;
    assert_eq!(first, second);
    assert_eq!(first.constraints, second.constraints);
}

/// A version the store does not hold refuses the derivation instead of answering a quietly smaller
/// set.
#[tokio::test]
async fn an_unknown_version_refuses_rather_than_narrowing_the_set() {
    let fixture = fixture().await;
    let alpha = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "alpha"),
    )
    .await;
    let named = vec![
        DocumentVersion {
            document: document("spec.alpha"),
            version: alpha,
        },
        // A version that was never published: a silent skip would derive a set the caller did not
        // name and present it as the container.
        DocumentVersion {
            document: document("spec.beta"),
            version: alpha + 99,
        },
    ];
    let derived = derive(&fixture.store, CONTAINER, &named).await;
    assert!(
        matches!(derived, SpokeResult::Reject(_)),
        "a missing version is a refusal, not a one-child answer: {derived:?}"
    );
}

/// A document whose bytes declare no path belongs to no container.
#[tokio::test]
async fn a_child_with_no_declared_path_belongs_to_no_container() {
    let fixture = fixture().await;
    let alpha = publish(
        &fixture,
        "spec.alpha",
        "spec/spec.alpha",
        &bytes("spec/spec.alpha", "policy", "alpha"),
    )
    .await;
    // The store does not compile, so a head without a metadata block can exist here; the derivation
    // reads no path from it and places it nowhere.
    let loose = publish(
        &fixture,
        "loose.leaf",
        "loose/loose.leaf",
        b"# No card\n\nBody.\n",
    )
    .await;
    let derived = derive_over(
        &fixture,
        &[
            (document("spec.alpha"), alpha),
            (document("loose.leaf"), loose),
        ],
    )
    .await;
    assert_eq!(
        derived
            .children
            .iter()
            .map(|child| child.document.entry_id.as_str())
            .collect::<Vec<_>>(),
        ["spec.alpha"],
        "the pathless document is under no container, not silently under this one"
    );
    assert_eq!(
        derived.summary,
        format!(
            "spec: 1 document(s); versions spec.alpha@{alpha}; kinds policy=1; tags audit retention"
        )
    );
}
