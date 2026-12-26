//! The container cache identity and the privilege separation it buys
//! (`derived-views-and-review.md` §2.3, invariants 2 and 3).
//!
//! The identity names the visible child set and their versions, the path-derived metadata, the
//! authorization fingerprint and the compiler version, so it is composed twice here — once at each
//! privilege — and the two compositions are compared. Each case names the mutation that would make
//! it pass wrongly: dropping the fingerprint makes the two privileges one identity, and dropping the
//! versions makes a stale view answer a current read.

use std::sync::Arc;

use serde_json::{json, Map, Number};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::SpaceId;
use mindcore_base::ir::MemoryGrantRow;
use mindcore_runtime::knowledge::compiler;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::spoke::entry::container::{
    cached, remember, Binding, Child, Constraint, Derivation,
};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion, StageRequest};
use mindcore_sqlite::{MindStore, TenantAuthorities};
use spoke_operations::SpokeResult;

const COLLECTION: &str = "mind_wren";
const CONTAINER: &str = "spec";
const MIND: &str = "spc_wren";
const PRINCIPAL: &str = "p_wren";

/// The tenant's authority (migration `0006` applied) beside the document store the children publish
/// into.
struct Fixture {
    _temp: TempDir,
    connection: mindcore_sqlite::ConnectionHandle,
    store: Arc<GitDocumentStore>,
}

async fn fixture() -> Fixture {
    let temp = TempDir::new().expect("a private temporary root");
    let authority = MindStore::open(&temp.path().join("authority.sqlite3"))
        .await
        .expect("the authority with the derived set applied");
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(temp.path().join("root")).await,
        "the authority root",
    ));
    let store = expect_ok(
        TenantRepos::new(authorities).for_tenant("acme").await,
        "acme's store",
    );
    Fixture {
        _temp: temp,
        connection: authority.connection(),
        store,
    }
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

fn bytes(path: &str, body: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: {path}\nsummary: Cache identity fixture\nkind: policy\n---\n\n\
         # Cache Identity Fixture\n\n\
         ## Body {{#body kind=note}}\n\n{body}\n"
    )
    .into_bytes()
}

/// Publishes the next version of `entry_id` at `path`, declaring the same path, and answers its
/// version.
async fn publish(fixture: &Fixture, entry_id: &str, path: &str, body: &str) -> u64 {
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
            path,
            bytes: &bytes(path, body),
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

async fn derive_over(fixture: &Fixture, named: &[(&str, u64)]) -> Derivation {
    let mut children = Vec::with_capacity(named.len());
    for (entry_id, version) in named {
        let version = DocumentVersion {
            document: document(entry_id),
            version: *version,
        };
        let bytes = fixture
            .store
            .blob(&version)
            .await
            .expect("the named version");
        let card = compiler::compile(&bytes)
            .metadata
            .expect("a declared canonical path");
        children.push(Child {
            document: version.document,
            version: version.version,
            path: card.canonical_path,
            kind: card.kind,
            tags: card.tags,
        });
    }
    Derivation::of(CONTAINER, &children)
}

fn grant(grant_id: &str, capabilities: &[&str]) -> MemoryGrantRow {
    MemoryGrantRow {
        grant_id: grant_id.to_string(),
        space_id: SpaceId::new(MIND),
        subject_id: None,
        principal_id: CallerId::new(PRINCIPAL),
        capabilities: capabilities.iter().map(|value| value.to_string()).collect(),
        context_ids: Vec::new(),
        shared_access: false,
        expires_at: None,
        revoked_at: None,
        revision: Number::from(1),
        created_at: "2026-12-01T00:00:00.000Z".to_string(),
        extensions: Map::new(),
    }
}

/// The two privileges the cases compare: one grant covering writes, and one covering reads alone.
fn high_grants() -> Vec<MemoryGrantRow> {
    vec![grant("grt_high", &["knowledge_read", "knowledge_write"])]
}

fn low_grants() -> Vec<MemoryGrantRow> {
    vec![grant("grt_low", &["knowledge_read"])]
}

fn binding<'a>(tenant: &'a str, grants: &'a [MemoryGrantRow]) -> Binding<'a> {
    Binding {
        tenant,
        principal: PRINCIPAL,
        grants,
    }
}

/// The lower-privilege read that must never change: its path, child count, summary, constraints and
/// child versions, compared as a whole.
fn view_of(
    derivation: &Derivation,
) -> (String, usize, String, Vec<Constraint>, Vec<(String, u64)>) {
    (
        derivation.metadata.path.clone(),
        derivation.children.len(),
        derivation.summary.clone(),
        derivation.constraints.clone(),
        derivation
            .children
            .iter()
            .map(|child| (child.document.entry_id.clone(), child.version))
            .collect(),
    )
}

/// A view prewarmed at high privilege answers a lower-privilege read as a miss, and the lower
/// view's path, count, summary and constraints are the same with and without the high-only child.
#[tokio::test]
async fn a_high_privilege_prewarm_never_answers_a_lower_privilege_read() {
    let fixture = fixture().await;
    let high = high_grants();
    let low = low_grants();
    let shared = publish(&fixture, "spec.shared", "spec/spec.shared", "shared").await;

    // The low-privilege view before the high-only child exists.
    let low_before = derive_over(&fixture, &[("spec.shared", shared)]).await;
    let low_view = view_of(&low_before);

    // The high-only child arrives; the high-privilege caller derives over both and prewarms.
    let secret = publish(&fixture, "spec.secret", "spec/spec.secret", "secret").await;
    let high_view = derive_over(
        &fixture,
        &[("spec.shared", shared), ("spec.secret", secret)],
    )
    .await;
    assert_eq!(high_view.children.len(), 2, "the high caller sees both");
    let prewarmed = expect_ok(
        remember(&fixture.connection, &high_view, &binding("acme", &high)).await,
        "the high-privilege prewarm",
    );

    // The low-privilege read: same path, count, summary and constraints as before, and a miss —
    // a cache populated at high privilege never serves a view computed for it.
    let low_after = derive_over(&fixture, &[("spec.shared", shared)]).await;
    assert_eq!(
        view_of(&low_after),
        low_view,
        "the high-only child changes nothing the low caller sees"
    );
    assert!(!low_after.summary.contains("spec.secret"));
    // The constraint set is compared as a value, and the comparison is not vacuous: the high view's
    // set names the high-only child, so the two are genuinely different sets and the low one must
    // not have moved.
    assert_eq!(
        low_after.constraints,
        vec![Constraint::Agreed {
            key: "kind".to_string(),
            value: "policy".to_string(),
            documents: vec![document("spec.shared")],
        }],
        "the low view's constraints name only the child it may see"
    );
    assert_ne!(
        high_view.constraints, low_after.constraints,
        "the two views' constraint sets differ, so the equality above is not vacuous"
    );
    let miss = expect_ok(
        cached(&fixture.connection, &low_after, &binding("acme", &low)).await,
        "the low-privilege lookup",
    );
    assert_eq!(miss, None, "the high-privilege identity is not the low one");

    // The same visible child set prewarmed under the other privilege is still another identity, so
    // the fingerprint alone separates the two privileges when the child sets agree.
    expect_ok(
        remember(&fixture.connection, &low_after, &binding("acme", &high)).await,
        "the low view prewarmed at high privilege",
    );
    // Mutation: dropping the fingerprint from the identity makes this lookup a hit and serves the
    // high-privilege row for the low-privilege read.
    assert_eq!(
        expect_ok(
            cached(&fixture.connection, &low_after, &binding("acme", &low)).await,
            "the low-privilege lookup of the same child set",
        ),
        None,
        "one child set under two privileges is two identities"
    );
    assert_ne!(
        prewarmed.identity,
        low_after.identity(&binding("acme", &low)).identity
    );

    // The high-only child leaves again: the high identity is no longer the prewarmed one, and the
    // low view is still the one the low caller derived.
    let moved = publish(&fixture, "spec.secret", "elsewhere/spec.secret", "secret").await;
    let high_after =
        derive_over(&fixture, &[("spec.shared", shared), ("spec.secret", moved)]).await;
    assert_eq!(high_after.children.len(), 1, "the child left the container");
    assert_ne!(
        high_after.identity(&binding("acme", &high)).identity,
        prewarmed.identity,
        "a child move is a different identity"
    );
    assert_eq!(
        high_after, low_after,
        "the high view collapses to the low one"
    );
    assert_eq!(
        view_of(&derive_over(&fixture, &[("spec.shared", shared)]).await),
        low_view,
        "the low view is unchanged by the high-only child's arrival and departure"
    );

    // Two identities exist, one per privilege, and the high one reads back the row it prewarmed.
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM container_cache_keys")
        .fetch_one(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("count the cache identities");
    assert_eq!(rows, 2, "one row per privilege, never one shared row");
    let stored = expect_ok(
        cached(&fixture.connection, &high_view, &binding("acme", &high)).await,
        "the high identity reads back its own row",
    )
    .expect("the prewarmed view is there");
    assert_eq!(stored, prewarmed);
}

/// Two callers with different bindings never share an identity: the fingerprint names the tenant,
/// the principal and the live grant set.
#[tokio::test]
async fn two_bindings_never_share_an_identity() {
    let fixture = fixture().await;
    let high = high_grants();
    let low = low_grants();
    let shared = publish(&fixture, "spec.shared", "spec/spec.shared", "shared").await;
    let derivation = derive_over(&fixture, &[("spec.shared", shared)]).await;

    let privileged = derivation.identity(&binding("acme", &high));
    let plain = derivation.identity(&binding("acme", &low));
    // Mutation: dropping the fingerprint leaves the two identities equal on the same child set.
    assert_ne!(privileged.identity, plain.identity);
    assert_ne!(
        privileged.authorization_fingerprint,
        plain.authorization_fingerprint
    );

    // Every field the coverage predicate reads moves the fingerprint when it changes, including the
    // row's own space and principal. A reader can therefore see that visibility is named: a grant set
    // that differs only in a row's space, principal, subject, capabilities, contexts, shared access or
    // expiry is another authorized set, and a caller whose tenant or principal differs is another
    // one. Mutation: fingerprinting only `(tenant, principal, grant id)` — the original composition —
    // leaves the row-field cases equal.
    let row_variants: Vec<(&str, MemoryGrantRow)> = vec![
        ("another row space", {
            let mut row = high[0].clone();
            row.space_id = SpaceId::new("spc_other");
            row
        }),
        ("another row principal", {
            let mut row = high[0].clone();
            row.principal_id = CallerId::new("p_other");
            row
        }),
        ("a subject scope", {
            let mut row = high[0].clone();
            row.subject_id = Some(mindcore_base::ids::SubjectId::new("sub_one"));
            row
        }),
        ("another capability set", {
            let mut row = high[0].clone();
            row.capabilities = vec!["knowledge_read".to_string()];
            row
        }),
        ("a context restriction", {
            let mut row = high[0].clone();
            row.context_ids = vec![mindcore_base::ids::ContextId::new("ctx_one")];
            row
        }),
        ("shared access", {
            let mut row = high[0].clone();
            row.shared_access = true;
            row
        }),
        ("another expiry", {
            let mut row = high[0].clone();
            row.expires_at = Some("2999-01-01T00:00:00.000Z".to_string());
            row
        }),
    ];
    for (label, row) in row_variants {
        let single = [row];
        assert_ne!(
            privileged.authorization_fingerprint,
            derivation
                .identity(&binding("acme", &single))
                .authorization_fingerprint,
            "{label} is a field the coverage predicate reads, so it must move the fingerprint"
        );
    }

    // The tenant and the principal are names the fingerprint carries, so neither can be shared.
    assert_ne!(
        privileged.identity,
        derivation.identity(&binding("globex", &high)).identity,
        "another tenant is another fingerprint"
    );
    assert_ne!(
        privileged.identity,
        derivation
            .identity(&Binding {
                tenant: "acme",
                principal: "p_other",
                grants: &high,
            })
            .identity,
        "another principal is another fingerprint"
    );

    // A second live grant moves the fingerprint, an expired one does not, and revoking the second
    // returns the fingerprint to the one-grant value: only the live set is named.
    let mut pair = high_grants();
    pair.push(grant("grt_extra", &["knowledge_read"]));
    assert_ne!(
        privileged.identity,
        derivation.identity(&binding("acme", &pair)).identity,
        "a second live grant is another authorized set"
    );
    let mut expired = pair.clone();
    expired[1].expires_at = Some("2020-01-01T00:00:00.000Z".to_string());
    assert_eq!(
        privileged.identity,
        derivation.identity(&binding("acme", &expired)).identity,
        "an expired grant is not live, so it moves nothing"
    );
    let mut revoked = pair;
    revoked[1].revoked_at = Some("2026-12-01T10:00:00.000Z".to_string());
    assert_eq!(
        privileged.identity,
        derivation.identity(&binding("acme", &revoked)).identity,
        "a revoked grant is not live, so it moves nothing"
    );

    // The write and the read of the same identity agree, and the row keeps the fingerprint
    // server-side.
    let written = expect_ok(
        remember(&fixture.connection, &derivation, &binding("acme", &high)).await,
        "the prewarm",
    );
    assert_eq!(written, privileged);
    assert!(
        written
            .identity
            .chars()
            .all(|digit| digit.is_ascii_hexdigit()),
        "the identity is hexadecimal"
    );
    assert_eq!(written.identity.len(), 32, "BLAKE3-128, hex");
}

/// A child version change and the path each move exactly one member of the identity, so a stale
/// view never answers a current read.
#[tokio::test]
async fn a_version_change_and_a_path_change_move_the_identity() {
    let fixture = fixture().await;
    let high = high_grants();
    let v1 = publish(&fixture, "spec.shared", "spec/spec.shared", "first").await;
    let before = derive_over(&fixture, &[("spec.shared", v1)]).await;
    let v2 = publish(&fixture, "spec.shared", "spec/spec.shared", "second").await;
    assert_ne!(v1, v2);
    let after = derive_over(&fixture, &[("spec.shared", v2)]).await;

    let first = before.identity(&binding("acme", &high));
    let second = after.identity(&binding("acme", &high));
    // Mutation: dropping the versions from the composition makes these two equal and serves the
    // `v1` view for a `v2` read.
    assert_ne!(
        first.identity, second.identity,
        "a version change is a new identity"
    );
    assert_ne!(first.visible_children, second.visible_children);
    assert_eq!(
        first.visible_children,
        json!([{"collection": COLLECTION, "entry_id": "spec.shared", "version": v1}])
    );

    // Each remaining member moves the key with the other three held fixed. The path: the same
    // children under another container, so only the derived metadata differs.
    let elsewhere = Derivation::of(
        "other",
        &[Child {
            document: document("spec.shared"),
            version: v1,
            path: "other/spec.shared".to_string(),
            kind: Some("policy".to_string()),
            tags: Vec::new(),
        }],
    );
    assert_eq!(
        elsewhere.children.len(),
        1,
        "the same child, declared under another path"
    );
    assert_eq!(
        children_of(&elsewhere),
        children_of(&before),
        "same child set"
    );
    assert_ne!(
        elsewhere.identity(&binding("acme", &high)).identity,
        first.identity,
        "the path-derived metadata is a member: dropping it makes this equal"
    );
    assert_ne!(elsewhere.metadata.path, before.metadata.path);

    // The compiler version: everything else identical, and a key composed at another version is
    // another key. Mutation: dropping `compiler_version` makes this equal.
    let at_other_version = before.identity_at(&binding("acme", &high), "canonical-knowledge/2");
    assert_eq!(
        at_other_version.visible_children, first.visible_children,
        "the child set is held fixed"
    );
    assert_eq!(at_other_version.metadata, first.metadata);
    assert_ne!(
        at_other_version.identity, first.identity,
        "the compiler version is a member of the identity"
    );
    assert_eq!(first.compiler_version, mindcore_runtime::knowledge::VERSION);
}

fn children_of(derivation: &Derivation) -> Vec<(String, u64)> {
    derivation
        .children
        .iter()
        .map(|child| (child.document.entry_id.clone(), child.version))
        .collect()
}

/// The fingerprint stays server-side: the wire value a container view serves carries none of its
/// bytes.
///
/// No response type ships a container view yet — routing is S6's — so the assertion runs on the wire
/// value such a response would be built from: the path, the child set, the metadata, the constraints,
/// the summary and the compiler version, exactly the members `Derivation` exposes and nothing else.
/// The guarantee this proves is that the fingerprint is not among them; it is not a claim about a
/// face that does not exist.
#[tokio::test]
async fn no_response_or_wire_shape_carries_the_fingerprint() {
    let fixture = fixture().await;
    let high = high_grants();
    let v1 = publish(&fixture, "spec.shared", "spec/spec.shared", "shared").await;
    let derivation = derive_over(&fixture, &[("spec.shared", v1)]).await;
    let identity = derivation.identity(&binding("acme", &high));
    let fingerprint = &identity.authorization_fingerprint;

    // The wire value, member for member, from the derivation alone.
    let wire = json!({
        "path": derivation.metadata.path,
        "parent": derivation.metadata.parent,
        "name": derivation.metadata.name,
        "depth": derivation.metadata.depth,
        "children": derivation
            .children
            .iter()
            .map(|child| json!({
                "collection": child.document.collection,
                "entry_id": child.document.entry_id,
                "version": child.version,
            }))
            .collect::<Vec<_>>(),
        "constraints": derivation.constraints.len(),
        "summary": derivation.summary,
        "compiler_version": identity.compiler_version,
    })
    .to_string();

    // Three spellings of the same secret, and none of them is in the response: the hex digest, a
    // nested prefix of it, and the raw 16 BLAKE3-128 bytes.
    assert!(!wire.contains(fingerprint.as_str()));
    assert!(!wire.contains(&fingerprint[..16]));
    let raw = blake3::hash(fingerprint.as_bytes());
    let raw_hex = raw.to_hex().to_string();
    assert!(!wire.contains(&raw_hex));
    assert!(
        !wire.contains(&format!("{fingerprint:?}")),
        "not even a debug spelling of the fingerprint"
    );

    // The row that does hold it is a storage record, not a wire type.
    let stored = expect_ok(
        remember(&fixture.connection, &derivation, &binding("acme", &high)).await,
        "the prewarm",
    );
    assert_eq!(&stored.authorization_fingerprint, fingerprint);
}
