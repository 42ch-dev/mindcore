//! The Knowledge seam contract suite.
//!
//! This file is the only admission evidence for a Knowledge provider: three
//! groups — [`read_group`], [`write_refusal_group`],
//! [`writable_publication_group`] — that a provider runs through a `&dyn`
//! binding, plus [`ExternalStore`], a complete implementation of all three
//! traits written outside the defining crate.
//!
//! A provider is only required to pass the groups it declares: a read-only
//! provider runs the read and write-refusal groups and is never handed a
//! publication case.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use mindcore_spi::knowledge::{
    MemoryDocumentStore, MemoryReadBinding, ReadOnlyDocumentStore,
};
use mindcore_spi::{
    AnchoredEntry, AttemptCredential, BatchCredential, BatchOutcome, ChangeEntry, CommitRef,
    Compilation, Compiler, CurrentView, DocumentDiff, DocumentHead, DocumentRef, DocumentStore,
    DocumentVersion, Finding, HydratedSpan, KnowledgeError, LineageBinding, LineageRecord,
    PublishOutcome, ReadBinding, ReadScope, SearchHit, Section, SectionHandle, StageRequest,
    StagedCandidate, StagingCredential, StoreCapabilities, UnpublishedReason,
};

/// The capability name every write method of a non-publishing provider refuses with.
const CAPABILITY_PUBLISH: &str = "knowledge.publish";
/// The capability name a strict batch is refused with.
const CAPABILITY_ATOMIC: &str = "knowledge.publish.atomic";
const COLLECTION: &str = "mind:contract";
const MIND: &str = "spc_contract";

/// Version one of the read fixture: one section.
const V1: &[u8] = b"# Alpha\n\none\n";
/// Version two: the head moved and one section was added.
const V2: &[u8] = b"# Alpha\n\none\n\n## Beta\n\ntwo\n";
/// The byte offset of `## Beta` inside [`V2`].
const V2_BETA_OFFSET: usize = 14;

fn refusal() -> KnowledgeError {
    KnowledgeError::CapabilityUnavailable(CAPABILITY_PUBLISH)
}

/// The read fixture's document.
fn document() -> DocumentRef {
    doc("alpha")
}

fn doc(entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: COLLECTION.to_owned(),
        entry_id: entry_id.to_owned(),
    }
}

fn scope() -> ReadScope {
    ReadScope {
        mind: MIND.to_owned(),
        collection: COLLECTION.to_owned(),
    }
}

fn key(document: &DocumentRef) -> String {
    format!("{}/{}", document.collection, document.entry_id)
}

fn version(document: &DocumentRef, number: u64) -> DocumentVersion {
    DocumentVersion {
        document: document.clone(),
        version: number,
    }
}

fn record(operation_id: &str) -> LineageRecord {
    LineageRecord {
        operation_id: operation_id.to_owned(),
        bindings: vec![LineageBinding {
            document: document(),
            from_section: "Alpha".to_owned(),
            to_section: "Beta".to_owned(),
        }],
    }
}

/// Stage one candidate, the shape every group uses.
async fn stage(
    store: &dyn DocumentStore,
    attempt: &AttemptCredential,
    document: &DocumentRef,
    base: Option<u64>,
    bytes: &[u8],
) -> StagedCandidate {
    let path = format!("docs/{}.md", document.entry_id);
    store
        .stage(StageRequest {
            document,
            path: &path,
            bytes,
            expected_base: base,
            attempt,
        })
        .await
        .expect("stage")
}

/// Seed the read fixture: two versions of [`document`].
///
/// Seeding is a call-site duty, not the read group's, so that group never
/// writes and a read-only provider runs it unchanged.
async fn seed_versions(store: &dyn DocumentStore) {
    let document = document();
    let attempt = store.begin_attempt().await.expect("attempt");
    for (base, bytes) in [(None, V1), (Some(1), V2)] {
        let candidate = stage(store, &attempt, &document, base, bytes).await;
        store.publish(&attempt, &candidate).await.expect("publish");
    }
    store.discard(&attempt).await.expect("discard");
}

/// ATX heading lines of `bytes` as `(byte offset, heading text)` pairs.
///
/// shortcut: the suite's fixtures carry no fenced code, so this helper tracks no
/// fences; the full rule lives with the providers that own it.
fn headings(bytes: &[u8]) -> Vec<(usize, String)> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let mut found = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let level = trimmed.len() - trimmed.trim_start_matches('#').len();
        let separated = matches!(trimmed.as_bytes().get(level), None | Some(b' ' | b'\t' | b'\n'));
        if (1..=6).contains(&level) && separated {
            found.push((
                offset + (line.len() - trimmed.len()),
                trimmed[level..].trim().to_owned(),
            ));
        }
        offset += line.len();
    }
    found
}

fn digest(text: &str) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// The suite's deterministic `Compiler`: ATX heading lines split the sections,
/// spans are half-open byte ranges, and nothing is ever a violation.
#[derive(Default)]
struct LineCompiler;

impl Compiler for LineCompiler {
    fn version(&self) -> &str {
        "lines-1"
    }

    fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError> {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let found = headings(bytes);
        let sections = found
            .iter()
            .enumerate()
            .map(|(index, (start, heading))| {
                let end = found.get(index + 1).map_or(text.len(), |(next, _)| *next);
                Section {
                    id: heading.clone(),
                    heading: heading.clone(),
                    span: *start..end,
                    digest: digest(&text[*start..end]),
                }
            })
            .collect();
        Ok(Compilation {
            sections,
            outline: found.into_iter().map(|(_, heading)| heading).collect(),
            digest: digest(&text),
            violations: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// group: read
// ---------------------------------------------------------------------------

/// Current view, versioned blob, changes, log, diff, and the binding surface.
///
/// The fixture ([`document`] at two versions) is seeded before the group runs,
/// so the group performs no write: a read-only provider runs it unchanged.
async fn read_group(store: &dyn DocumentStore, reader: &dyn ReadBinding) {
    let document = document();
    let scope = scope();
    let v1 = version(&document, 1);
    let v2 = version(&document, 2);

    // AC4: every store read answers from the version chain.
    assert_eq!(
        store.head(&document).await.expect("head"),
        Some(DocumentHead {
            document: document.clone(),
            version: 2,
            deleted: false,
        })
    );
    assert_eq!(store.blob(&v1).await.expect("blob v1"), V1.to_vec());
    assert_eq!(store.blob(&v2).await.expect("blob v2"), V2.to_vec());

    let changes = store.changes(&document).await.expect("changes");
    assert_eq!(
        changes.iter().map(|entry| entry.version).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_ne!(changes[0].commit, changes[1].commit);
    assert!(changes.iter().all(|entry| !entry.deleted));

    assert_eq!(store.log(&v1, &v2).await.expect("log").len(), 2);
    assert_eq!(store.log(&v2, &v2).await.expect("log to head").len(), 1);
    assert!(matches!(
        store.log(&v1, &v1).await.expect("log one").as_slice(),
        [only] if only.version == 1
    ));

    let diff = store.diff(&v1, &v2).await.expect("diff");
    assert_eq!(diff.added_sections, vec!["Beta".to_owned()]);
    assert!(diff.removed_sections.is_empty());
    assert!(!diff.deleted);

    // AC8: a current view is pinned to the head, and a view pinned to the
    // version the head moved past answers `ViewStale`.
    let view = reader.ensure_view(&scope, &document).await.expect("view");
    assert_eq!(view.head, 2);
    assert_eq!(view.document, document);
    assert_eq!(reader.revalidate(&view).await, Ok(()));
    let superseded = CurrentView {
        head: 1,
        ..view
    };
    assert_eq!(
        reader.revalidate(&superseded).await,
        Err(KnowledgeError::ViewStale)
    );

    // AC8: hydration names a version, so it returns that version's bytes after
    // the document moved and never answers `ViewStale`.
    let handle = SectionHandle {
        document: document.clone(),
        version: 1,
        section: "Alpha".to_owned(),
    };
    let hydrated = reader
        .hydrate(&scope, &handle)
        .await
        .expect("hydrate never answers ViewStale");
    assert_eq!(hydrated.bytes, V1.to_vec());
    assert_eq!(hydrated.handle, handle);

    // S1 has no projection, anchor store or drift engine yet.
    assert!(reader
        .search(&scope, "alpha", 10)
        .await
        .expect("search")
        .is_empty());
    assert!(reader
        .anchored(&scope, &handle)
        .await
        .expect("anchored")
        .is_empty());
    assert!(reader
        .findings(&scope, &document)
        .await
        .expect("findings")
        .is_empty());
}

// ---------------------------------------------------------------------------
// group: write refusal
// ---------------------------------------------------------------------------

/// Probe the store once; the two branches are mutually exclusive.
///
/// A provider that cannot publish refuses all six write methods with the same
/// variant and the same capability name; a provider that can publish answers
/// the stale fence and the absent id instead.
async fn write_refusal_group(store: &dyn DocumentStore) {
    let document = document();
    let probe = store.begin_attempt().await;

    let attempt = match probe {
        // AC9: one named capability, from every one of the six write methods.
        Err(KnowledgeError::CapabilityUnavailable(capability)) => {
            assert_eq!(capability, CAPABILITY_PUBLISH); // AC9
            assert_eq!(
                store.capabilities(),
                StoreCapabilities {
                    atomic_multi_publish: false
                }
            ); // AC9
            let attempt = AttemptCredential("probe-attempt".to_owned());
            let candidate = StagedCandidate {
                document: document.clone(),
                commit: CommitRef("probe-commit".to_owned()),
                version: 3,
                staging: StagingCredential("probe-staging".to_owned()),
            };
            assert_eq!(
                store
                    .stage(StageRequest {
                        document: &document,
                        path: "docs/alpha.md",
                        bytes: V2,
                        expected_base: Some(2),
                        attempt: &attempt,
                    })
                    .await,
                Err(refusal())
            ); // AC9
            assert_eq!(store.publish(&attempt, &candidate).await, Err(refusal())); // AC9
            assert_eq!(
                store
                    .publish_batch("op-refused", &attempt, &[candidate], None, false)
                    .await,
                Err(refusal())
            ); // AC9
            assert_eq!(store.discard(&attempt).await, Err(refusal())); // AC9
            assert_eq!(
                store
                    .write_lineage(&LineageRecord {
                        operation_id: "op-refused".to_owned(),
                        bindings: Vec::new(),
                    })
                    .await,
                Err(refusal())
            ); // AC9

            // AC9: the six reads still answer — only the write face is refused.
            assert_eq!(
                store.head(&document).await.expect("head"),
                Some(DocumentHead {
                    document: document.clone(),
                    version: 2,
                    deleted: false,
                })
            );
            assert_eq!(store.blob(&version(&document, 1)).await, Ok(V1.to_vec()));
            return;
        }
        Ok(attempt) => attempt,
        Err(other) => panic!("begin_attempt answered {other:?}"),
    };

    // AC4: the writable branch — the stale fence and the absent id.
    let stale = store
        .stage(StageRequest {
            document: &document,
            path: "docs/alpha.md",
            bytes: V1,
            expected_base: Some(99),
            attempt: &attempt,
        })
        .await;
    assert!(
        matches!(
            stale,
            Err(KnowledgeError::StaleBase {
                expected: 99,
                current: 2,
                ..
            })
        ),
        "expected a stale fence, got {stale:?}"
    ); // AC4
    assert!(matches!(
        store.blob(&version(&document, 7)).await,
        Err(KnowledgeError::NotFound(_))
    )); // AC4
    let unknown = doc("never-created");
    assert!(matches!(
        store.blob(&version(&unknown, 1)).await,
        Err(KnowledgeError::NotFound(_))
    )); // AC4

    // The probe is released as soon as it is done with.
    store.discard(&attempt).await.expect("release the probe");
}

// ---------------------------------------------------------------------------
// group: writable publication
// ---------------------------------------------------------------------------

/// Every publication obligation: root create, tombstone, related sets, the
/// revoked/expired recipes, and the lineage and atomicity preconditions.
async fn writable_publication_group(store: &dyn DocumentStore) {
    let attempt = store.begin_attempt().await.expect("attempt");

    // A root create targets an absent head; ids are never reused.
    let root = doc("root");
    assert_eq!(store.head(&root).await.expect("head"), None);
    let created = stage(store, &attempt, &root, None, b"# Root\n\nbody\n").await;
    assert_eq!(created.version, 1);
    assert_eq!(
        store.publish(&attempt, &created).await.expect("publish"),
        version(&root, 1)
    );
    assert_eq!(
        store.blob(&version(&root, 1)).await.expect("blob"),
        b"# Root\n\nbody\n".to_vec()
    );
    assert_eq!(
        store
            .stage(StageRequest {
                document: &root,
                path: "docs/root.md",
                bytes: b"# Root\n\nbody\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await,
        Err(KnowledgeError::AlreadyExists("root".to_owned()))
    );

    // A zero-byte candidate is the tombstone version.
    let stone = doc("stone");
    let stone_v1 = stage(store, &attempt, &stone, None, b"# Stone\n").await;
    store.publish(&attempt, &stone_v1).await.expect("publish");
    let stone_v2 = stage(store, &attempt, &stone, Some(1), b"").await;
    store.publish(&attempt, &stone_v2).await.expect("publish");
    let head = store.head(&stone).await.expect("head").expect("head");
    assert_eq!(head.version, 2);
    assert!(head.deleted);
    assert_eq!(store.blob(&version(&stone, 2)).await, Ok(Vec::new()));
    let changes = store.changes(&stone).await.expect("changes");
    assert!(changes[1].deleted && !changes[0].deleted);

    // AC5: two distinct stagings of one document under a non-strict batch. The
    // first publishes, the second answers `HeadMoved`; the set is not committed
    // and the document stops at the new version.
    let set = doc("set");
    let set_v1 = stage(store, &attempt, &set, None, b"# Set\n").await;
    store.publish(&attempt, &set_v1).await.expect("publish");
    let first = stage(store, &attempt, &set, Some(1), b"# Set\n\nfirst\n").await;
    let second = stage(store, &attempt, &set, Some(1), b"# Set\n\nsecond\n").await;
    assert_ne!(first.staging, second.staging);
    let outcome = store
        .publish_batch("op-partial", &attempt, &[first.clone(), second.clone()], None, false)
        .await
        .expect("publish batch");
    assert!(!outcome.is_committed()); // AC5
    assert!(
        matches!(outcome.outcomes[0], PublishOutcome::Published { version: 2, .. }),
        "first target publishes: {:?}",
        outcome.outcomes[0]
    ); // AC5
    assert!(
        matches!(
            outcome.outcomes[1],
            PublishOutcome::Unpublished {
                reason: UnpublishedReason::HeadMoved,
                ..
            }
        ),
        "second target loses the fence: {:?}",
        outcome.outcomes[1]
    ); // AC5
    assert_eq!(
        store.head(&set).await.expect("head").map(|head| head.version),
        Some(2)
    ); // AC5
    assert_eq!(
        store.blob(&version(&set, 2)).await.expect("blob"),
        b"# Set\n\nfirst\n".to_vec()
    ); // AC5

    // AC12: a decided batch refuses `discard` and keeps every credential, so a
    // spent parent answers `StaleBase` — never `StagingExpired`.
    assert_eq!(
        store.discard(&attempt).await,
        Err(KnowledgeError::InvalidDocument(
            "attempt decided a batch".to_owned()
        ))
    ); // AC12
    for candidate in [&first, &second] {
        assert!(
            matches!(
                store.publish(&attempt, candidate).await,
                Err(KnowledgeError::StaleBase {
                    expected: 1,
                    current: 2,
                    ..
                })
            ),
            "credential of {} is retained past the decision",
            key(&candidate.document)
        ); // AC12
    }
    // AC12: the decision neither revokes the attempt nor expires a credential
    // it did not spend — a further candidate staged and published afterwards
    // still answers `Ok`.
    let spare = doc("spare");
    let spare_candidate = stage(store, &attempt, &spare, None, b"# Spare\n").await;
    assert_eq!(
        store
            .publish(&attempt, &spare_candidate)
            .await
            .expect("a decided batch does not expire other credentials"),
        version(&spare, 1)
    ); // AC12

    // AC12: the decision ref survives too, so the operation id cannot decide twice.
    let late = store.begin_attempt().await.expect("attempt");
    let restaged = stage(store, &late, &set, Some(2), b"# Set\n\nthird\n").await;
    assert_eq!(
        store
            .publish_batch("op-partial", &late, &[restaged], None, false)
            .await,
        Err(KnowledgeError::AlreadyExists("op-partial".to_owned()))
    ); // AC12
    store.discard(&late).await.expect("discard");

    // AC6 recipe 2, AC15: a consumed credential answers `StagingExpired`, and
    // the expired check runs before the fence check.
    let escaped = doc("escaped");
    let escaped_v1 = stage(store, &attempt, &escaped, None, b"# Escaped\n").await;
    store.publish(&attempt, &escaped_v1).await.expect("publish");
    let spent = stage(store, &attempt, &escaped, Some(1), b"# Escaped\n\nnext\n").await;
    store.publish(&attempt, &spent).await.expect("publish");
    assert_eq!(
        store.publish(&attempt, &spent).await,
        Err(KnowledgeError::StagingExpired)
    ); // AC6 AC15

    // AC6 recipe 1, AC15: revoked wins over expired, and revoked is checked
    // before the fence, so even a stale `expected_base` answers `AttemptRevoked`.
    let revoked = store.begin_attempt().await.expect("attempt");
    let doomed = doc("doomed");
    let doomed_candidate = stage(store, &revoked, &doomed, None, b"# Doomed\n").await;
    store.discard(&revoked).await.expect("discard");
    assert_eq!(
        store.publish(&revoked, &doomed_candidate).await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6
    assert_eq!(
        store
            .stage(StageRequest {
                document: &document(),
                path: "docs/alpha.md",
                bytes: V1,
                expected_base: Some(99),
                attempt: &revoked,
            })
            .await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6 AC15
    assert_eq!(
        store
            .publish_batch("op-revoked", &revoked, &[doomed_candidate], None, false)
            .await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6
    // A pre-decision refusal writes nothing: the head is still absent, and the
    // same operation id is still decidable by a live attempt.
    assert_eq!(store.head(&doomed).await.expect("head"), None); // AC15
    let retry = store.begin_attempt().await.expect("attempt");
    let retried = stage(store, &retry, &doomed, None, b"# Doomed\n").await;
    assert!(store
        .publish_batch("op-revoked", &retry, &[retried], None, false)
        .await
        .expect("decide")
        .is_committed()); // AC15
    // `discard` is idempotent and keeps the revocation marker.
    store.discard(&revoked).await.expect("discard is idempotent");
    assert_eq!(
        store.publish(&revoked, &StagedCandidate {
            document: doomed.clone(),
            commit: CommitRef("gone".to_owned()),
            version: 2,
            staging: StagingCredential("gone".to_owned()),
        }).await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC6

    // AC7: a lineage record outlives the staging set it described.
    let lineage_attempt = store.begin_attempt().await.expect("attempt");
    let lineaged = stage(store, &lineage_attempt, &doc("lineage"), None, b"# Lineage\n").await;
    let lineage_record = record("op-lineage");
    store
        .write_lineage(&lineage_record)
        .await
        .expect("write_lineage");
    store
        .discard(&lineage_attempt)
        .await
        .expect("discard the staging set");
    assert_eq!(
        store.lineage("op-lineage").await.expect("lineage"),
        Some(lineage_record)
    ); // AC7
    assert_eq!(store.lineage("op-unknown").await.expect("lineage"), None);
    // The staging set it described is gone with the attempt.
    assert_eq!(
        store.publish(&lineage_attempt, &lineaged).await,
        Err(KnowledgeError::AttemptRevoked)
    ); // AC7

    // AC13: the lineage write precedes the batch decision ref. A conflicting
    // record under the same operation id fails the batch before any head moves
    // and consumes no credential, so the retry with the stored record decides.
    let pre_a = doc("pre-a");
    let pre_b = doc("pre-b");
    let pre_attempt = store.begin_attempt().await.expect("attempt");
    let a = stage(store, &pre_attempt, &pre_a, None, b"# Pre A\n").await;
    let b = stage(store, &pre_attempt, &pre_b, None, b"# Pre B\n").await;
    let stored = record("op-pre");
    store.write_lineage(&stored).await.expect("write_lineage");
    let conflicting = LineageRecord {
        operation_id: "op-pre".to_owned(),
        bindings: vec![LineageBinding {
            document: pre_a.clone(),
            from_section: "Alpha".to_owned(),
            to_section: "Gamma".to_owned(),
        }],
    };
    assert_eq!(
        store
            .publish_batch(
                "op-pre",
                &pre_attempt,
                &[a.clone(), b.clone()],
                Some(&conflicting),
                false,
            )
            .await,
        Err(KnowledgeError::AlreadyExists("op-pre".to_owned()))
    ); // AC13
    assert_eq!(store.head(&pre_a).await.expect("head"), None); // AC13
    assert_eq!(store.head(&pre_b).await.expect("head"), None); // AC13
    assert_eq!(
        store.lineage("op-pre").await.expect("lineage"),
        Some(stored.clone())
    ); // AC13
    let decided = store
        .publish_batch("op-pre", &pre_attempt, &[a, b], Some(&stored), false)
        .await
        .expect("the retry decides");
    assert!(decided.is_committed()); // AC13

    // AC15: one staging credential publishes once, whatever the atomicity
    // demand, and the refusal leaves the credential intact.
    let dup_attempt = store.begin_attempt().await.expect("attempt");
    let duplicated = stage(store, &dup_attempt, &doc("duplicate"), None, b"# Duplicate\n").await;
    assert_eq!(
        store
            .publish_batch(
                "op-duplicate",
                &dup_attempt,
                &[duplicated.clone(), duplicated.clone()],
                None,
                false,
            )
            .await,
        Err(KnowledgeError::InvalidDocument(
            "duplicate staging credential".to_owned()
        ))
    ); // AC15
    assert!(store
        .publish_batch("op-duplicate", &dup_attempt, &[duplicated], None, false)
        .await
        .expect("the same operation id decides")
        .is_committed()); // AC15

    // AC14: a strict batch is refused before any write on a provider without
    // the capability; on one that has it, a moved parent is refused instead.
    if store.capabilities().atomic_multi_publish {
        let atomic = doc("atomic");
        let blocked = store.begin_attempt().await.expect("attempt");
        let stale = stage(store, &blocked, &atomic, None, b"# Atomic\n").await;
        let mover = store.begin_attempt().await.expect("attempt");
        let moved = stage(store, &mover, &atomic, None, b"# Atomic\n\nother\n").await;
        store.publish(&mover, &moved).await.expect("publish");
        assert!(
            matches!(
                store
                    .publish_batch("op-atomic", &blocked, &[stale], None, true)
                    .await,
                Err(KnowledgeError::StaleBase {
                    expected: 0,
                    current: 1,
                    ..
                })
            ),
            "a strict batch refuses a moved parent before the decision point"
        ); // AC14
        assert_eq!(
            store.head(&atomic).await.expect("head").map(|h| h.version),
            Some(1)
        ); // AC14
        // No decision ref was written: the same operation id still decides.
        let restaged = stage(store, &blocked, &atomic, Some(1), b"# Atomic\n\nthird\n").await;
        assert!(store
            .publish_batch("op-atomic", &blocked, &[restaged], None, true)
            .await
            .expect("the same operation id decides")
            .is_committed()); // AC14 AC15
    } else {
        let atomic = doc("atomic");
        let strict_attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(store, &strict_attempt, &atomic, None, b"# Atomic\n").await;
        assert_eq!(
            store
                .publish_batch(
                    "op-atomic",
                    &strict_attempt,
                    std::slice::from_ref(&candidate),
                    None,
                    true
                )
                .await,
            Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC))
        ); // AC14
        assert_eq!(store.head(&atomic).await.expect("head"), None); // AC14
        // Nothing was written: the credential and the operation id survive.
        assert!(store
            .publish_batch("op-atomic", &strict_attempt, &[candidate], None, false)
            .await
            .expect("the same operation id decides")
            .is_committed()); // AC14 AC15
    }
}

// ---------------------------------------------------------------------------
// external provider: AC2
// ---------------------------------------------------------------------------

/// A complete Knowledge provider written outside the defining crate.
///
/// AC2's witness: it names only the published DTOs, implements all three
/// traits, and passes the same three groups the crate's own providers run.
#[derive(Default)]
struct ExternalStore {
    compiler: LineCompiler,
    state: Mutex<ExternalState>,
}

#[derive(Default)]
struct ExternalState {
    next: u64,
    /// Issued attempts: `true` while live, `false` once revoked.
    attempts: BTreeMap<String, bool>,
    staging: BTreeMap<String, ExternalStaging>,
    chains: BTreeMap<String, Vec<ExternalVersion>>,
    lineage: BTreeMap<String, LineageRecord>,
    /// Decided batch refs: operation id to the attempt that decided it.
    batches: BTreeMap<String, String>,
}

struct ExternalStaging {
    attempt: String,
    document: DocumentRef,
    commit: CommitRef,
    version: u64,
    bytes: Vec<u8>,
}

struct ExternalVersion {
    commit: CommitRef,
    bytes: Vec<u8>,
}

/// One batch candidate resolved against its staged record.
struct Resolved {
    staging: String,
    document: DocumentRef,
    version: u64,
    commit: CommitRef,
    bytes: Vec<u8>,
}

impl ExternalState {
    fn mint(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}-{}", self.next)
    }

    fn head_of(&self, document: &DocumentRef) -> Option<(u64, bool)> {
        self.chains.get(&key(document)).map(|chain| {
            (
                chain.len() as u64,
                chain.last().is_some_and(|version| version.bytes.is_empty()),
            )
        })
    }

    /// Checks 1 and 2 of every write path: revoked before absent.
    fn live(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        match self.attempts.get(&attempt.0) {
            Some(true) => Ok(()),
            Some(false) => Err(KnowledgeError::AttemptRevoked),
            None => Err(KnowledgeError::NotFound("attempt".to_owned())),
        }
    }

    /// The staged record this credential names, when every caller-held field
    /// agrees with what the provider recorded.
    fn staged(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<&ExternalStaging, KnowledgeError> {
        let staged = self
            .staging
            .get(&candidate.staging.0)
            .filter(|staged| staged.attempt == attempt.0)
            .ok_or(KnowledgeError::StagingExpired)?;
        if staged.document != candidate.document
            || staged.commit != candidate.commit
            || staged.version != candidate.version
        {
            return Err(KnowledgeError::InvalidDocument(format!(
                "candidate disagrees with its staged record: {}",
                key(&candidate.document)
            )));
        }
        Ok(staged)
    }

    fn write_lineage(&mut self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        match self.lineage.get(&record.operation_id) {
            Some(existing) if existing == record => Ok(()),
            Some(_) => Err(KnowledgeError::AlreadyExists(record.operation_id.clone())),
            None => {
                self.lineage
                    .insert(record.operation_id.clone(), record.clone());
                Ok(())
            }
        }
    }
}

impl ExternalStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, ExternalState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[async_trait]
impl DocumentStore for ExternalStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities {
            atomic_multi_publish: true,
        }
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        let mut state = self.lock();
        let id = state.mint("attempt");
        state.attempts.insert(id.clone(), true);
        Ok(AttemptCredential(id))
    }

    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
        Ok(self
            .lock()
            .head_of(document)
            .map(|(version, deleted)| DocumentHead {
                document: document.clone(),
                version,
                deleted,
            }))
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        let state = self.lock();
        let chain = state
            .chains
            .get(&key(&version.document))
            .ok_or_else(|| KnowledgeError::NotFound(key(&version.document)))?;
        Ok(chain_record(chain, version)?.bytes.clone())
    }

    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        let mut state = self.lock();
        state.live(request.attempt)?;
        let head = state.head_of(request.document);
        match request.expected_base {
            Some(expected) => {
                let current = head.map_or(0, |(version, _)| version);
                if current != expected {
                    return Err(KnowledgeError::StaleBase {
                        document: key(request.document),
                        expected,
                        current,
                    });
                }
            }
            None => {
                if head.is_some() {
                    return Err(KnowledgeError::AlreadyExists(request.document.entry_id.clone()));
                }
            }
        }
        if !is_canonical_path(request.path) {
            return Err(KnowledgeError::InvalidDocument(format!(
                "non-canonical path: {}",
                request.path
            )));
        }
        let attempt = request.attempt.0.clone();
        let number = head.map_or(1, |(version, _)| version + 1);
        let commit = CommitRef(state.mint("commit"));
        let staging = StagingCredential(state.mint("staging"));
        state.staging.insert(
            staging.0.clone(),
            ExternalStaging {
                attempt,
                document: request.document.clone(),
                commit: commit.clone(),
                version: number,
                bytes: request.bytes.to_vec(),
            },
        );
        Ok(StagedCandidate {
            document: request.document.clone(),
            commit,
            version: number,
            staging,
        })
    }

    async fn publish(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        let mut state = self.lock();
        state.live(attempt)?;
        let staged = state.staged(attempt, candidate)?;
        let current = state
            .head_of(&staged.document)
            .map_or(0, |(version, _)| version);
        if current != staged.version - 1 {
            return Err(KnowledgeError::StaleBase {
                document: key(&staged.document),
                expected: staged.version - 1,
                current,
            });
        }
        let document = staged.document.clone();
        let number = staged.version;
        let record = ExternalVersion {
            commit: staged.commit.clone(),
            bytes: staged.bytes.clone(),
        };
        state.staging.remove(&candidate.staging.0);
        state.chains.entry(key(&document)).or_default().push(record);
        Ok(version(&document, number))
    }

    async fn publish_batch(
        &self,
        operation_id: &str,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        let mut state = self.lock();
        state.live(attempt)?;
        if require_atomic && !self.capabilities().atomic_multi_publish {
            return Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC));
        }
        if candidates.is_empty() {
            return Err(KnowledgeError::InvalidDocument("empty batch".to_owned()));
        }
        let mut staged = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            // Check 5 and point 5: the staged record, never the caller's value,
            // names the bytes, the commit, the version and the parent.
            let record = state.staged(attempt, candidate)?;
            staged.push(Resolved {
                staging: candidate.staging.0.clone(),
                document: record.document.clone(),
                version: record.version,
                commit: record.commit.clone(),
                bytes: record.bytes.clone(),
            });
        }
        // Check 6: one credential publishes once, so a repeat is refused
        // before the decision point whatever the atomicity demand.
        let mut credentials = BTreeSet::new();
        for candidate in &staged {
            if !credentials.insert(candidate.staging.clone()) {
                return Err(KnowledgeError::InvalidDocument(
                    "duplicate staging credential".to_owned(),
                ));
            }
        }
        if require_atomic {
            let mut targets = BTreeSet::new();
            for candidate in &staged {
                if !targets.insert(key(&candidate.document)) {
                    return Err(KnowledgeError::InvalidDocument(format!(
                        "duplicate target: {}",
                        key(&candidate.document)
                    )));
                }
            }
        }
        // Check 7: the first candidate whose parent moved, in input order.
        for candidate in &staged {
            let current = state.head_of(&candidate.document).map_or(0, |(head, _)| head);
            if current != candidate.version - 1 {
                return Err(KnowledgeError::StaleBase {
                    document: key(&candidate.document),
                    expected: candidate.version - 1,
                    current,
                });
            }
        }
        if let Some(record) = lineage {
            if record.operation_id != operation_id {
                return Err(KnowledgeError::InvalidDocument(
                    "lineage operation id".to_owned(),
                ));
            }
            state.write_lineage(record)?;
        }
        if state.batches.contains_key(operation_id) {
            return Err(KnowledgeError::AlreadyExists(operation_id.to_owned()));
        }
        let batch = BatchCredential(state.mint("batch"));
        state.batches.insert(operation_id.to_owned(), attempt.0.clone());
        let mut outcomes = Vec::with_capacity(staged.len());
        for Resolved {
            document,
            version: number,
            commit,
            bytes,
            ..
        } in staged
        {
            let current = state.head_of(&document).map_or(0, |(head, _)| head);
            if current != number - 1 {
                outcomes.push(PublishOutcome::Unpublished {
                    document,
                    reason: UnpublishedReason::HeadMoved,
                });
                continue;
            }
            state
                .chains
                .entry(key(&document))
                .or_default()
                .push(ExternalVersion { commit: commit.clone(), bytes });
            outcomes.push(PublishOutcome::Published {
                document,
                version: number,
                commit,
            });
        }
        Ok(BatchOutcome { batch, outcomes })
    }

    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        let mut state = self.lock();
        match state.attempts.get(&attempt.0) {
            Some(false) => return Ok(()),
            Some(true) => {}
            None => return Err(KnowledgeError::NotFound("attempt".to_owned())),
        }
        if state
            .batches
            .values()
            .any(|decided_by| *decided_by == attempt.0)
        {
            return Err(KnowledgeError::InvalidDocument(
                "attempt decided a batch".to_owned(),
            ));
        }
        state.attempts.insert(attempt.0.clone(), false);
        state.staging.retain(|_, staged| staged.attempt != attempt.0);
        Ok(())
    }

    async fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
        Ok(self.lock().lineage.get(operation_id).cloned())
    }

    async fn write_lineage(&self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        self.lock().write_lineage(record)
    }

    async fn changes(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        let state = self.lock();
        let chain = state
            .chains
            .get(&key(document))
            .ok_or_else(|| KnowledgeError::NotFound(key(document)))?;
        Ok(chain
            .iter()
            .enumerate()
            .map(|(index, version)| ChangeEntry {
                version: index as u64 + 1,
                commit: version.commit.clone(),
                deleted: version.bytes.is_empty(),
            })
            .collect())
    }

    async fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        if from.document != to.document {
            return Err(KnowledgeError::InvalidDocument(
                "log range spans two documents".to_owned(),
            ));
        }
        let state = self.lock();
        let chain = state
            .chains
            .get(&key(&to.document))
            .ok_or_else(|| KnowledgeError::NotFound(key(&to.document)))?;
        let head = chain.len() as u64;
        if from.version < 1 || from.version > head || to.version < 1 || to.version > head {
            return Err(KnowledgeError::NotFound(format!(
                "{} log {}..{}",
                key(&to.document),
                from.version,
                to.version
            )));
        }
        Ok(chain
            .iter()
            .enumerate()
            .map(|(index, version)| (index as u64 + 1, version))
            .filter(|(number, _)| *number >= from.version && *number <= to.version)
            .map(|(number, version)| ChangeEntry {
                version: number,
                commit: version.commit.clone(),
                deleted: version.bytes.is_empty(),
            })
            .collect())
    }

    async fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<DocumentDiff, KnowledgeError> {
        if from.document != to.document {
            return Err(KnowledgeError::InvalidDocument(
                "diff spans two documents".to_owned(),
            ));
        }
        let state = self.lock();
        let chain = state
            .chains
            .get(&key(&to.document))
            .ok_or_else(|| KnowledgeError::NotFound(key(&to.document)))?;
        let before = chain_record(chain, from)?;
        let after = chain_record(chain, to)?;
        let before_sections: Vec<String> = headings(&before.bytes)
            .into_iter()
            .map(|(_, heading)| heading)
            .collect();
        let after_sections: Vec<String> = headings(&after.bytes)
            .into_iter()
            .map(|(_, heading)| heading)
            .collect();
        Ok(DocumentDiff {
            from: from.clone(),
            to: to.clone(),
            deleted: after.bytes.is_empty(),
            added_sections: after_sections
                .iter()
                .filter(|heading| !before_sections.contains(heading))
                .cloned()
                .collect(),
            removed_sections: before_sections
                .iter()
                .filter(|heading| !after_sections.contains(heading))
                .cloned()
                .collect(),
        })
    }
}

fn chain_record<'a>(
    chain: &'a [ExternalVersion],
    version: &DocumentVersion,
) -> Result<&'a ExternalVersion, KnowledgeError> {
    version
        .version
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .and_then(|index| chain.get(index))
        .ok_or_else(|| {
            KnowledgeError::NotFound(format!("{}@{}", key(&version.document), version.version))
        })
}

fn is_canonical_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('/') && !path.split('/').any(|segment| segment == "..")
}

impl Compiler for ExternalStore {
    fn version(&self) -> &str {
        self.compiler.version()
    }

    fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError> {
        self.compiler.compile(bytes)
    }
}

#[async_trait]
impl ReadBinding for ExternalStore {
    async fn ensure_view(
        &self,
        _scope: &ReadScope,
        document: &DocumentRef,
    ) -> Result<CurrentView, KnowledgeError> {
        match DocumentStore::head(self, document).await? {
            Some(head) if !head.deleted => Ok(CurrentView {
                document: document.clone(),
                head: head.version,
                compiler_version: self.compiler.version().to_owned(),
            }),
            _ => Err(KnowledgeError::NotFound(key(document))),
        }
    }

    async fn revalidate(&self, view: &CurrentView) -> Result<(), KnowledgeError> {
        let head = DocumentStore::head(self, &view.document).await?;
        match head {
            Some(head)
                if !head.deleted
                    && head.version == view.head
                    && self.compiler.version() == view.compiler_version =>
            {
                Ok(())
            }
            _ => Err(KnowledgeError::ViewStale),
        }
    }

    async fn search(
        &self,
        _scope: &ReadScope,
        _query: &str,
        _limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        Ok(Vec::new())
    }

    async fn hydrate(
        &self,
        _scope: &ReadScope,
        handle: &SectionHandle,
    ) -> Result<HydratedSpan, KnowledgeError> {
        let bytes = DocumentStore::blob(
            self,
            &DocumentVersion {
                document: handle.document.clone(),
                version: handle.version,
            },
        )
        .await?;
        let compilation = self.compiler.compile(&bytes)?;
        let section = compilation
            .sections
            .iter()
            .find(|section| section.id == handle.section)
            .ok_or_else(|| KnowledgeError::NotFound(handle.section.clone()))?;
        let span = bytes.get(section.span.clone()).ok_or_else(|| {
            KnowledgeError::ProviderFailed("section span outside the version bytes".to_owned())
        })?;
        Ok(HydratedSpan {
            handle: handle.clone(),
            bytes: span.to_vec(),
        })
    }

    async fn anchored(
        &self,
        _scope: &ReadScope,
        _handle: &SectionHandle,
    ) -> Result<Vec<AnchoredEntry>, KnowledgeError> {
        Ok(Vec::new())
    }

    async fn findings(
        &self,
        _scope: &ReadScope,
        _document: &DocumentRef,
    ) -> Result<Vec<Finding>, KnowledgeError> {
        Ok(Vec::new())
    }
}

// ---------------------------------------------------------------------------
// non-atomic wrapper: AC14's refusal branch
// ---------------------------------------------------------------------------

/// A provider that forwards every call but advertises no atomic publication.
///
/// AC14 needs a provider whose writes answer `Ok` and whose strict batch is
/// refused; `ReadOnlyDocumentStore` refuses every write, so it cannot reach it.
struct NonAtomicStore {
    inner: Arc<dyn DocumentStore>,
}

#[async_trait]
impl DocumentStore for NonAtomicStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities {
            atomic_multi_publish: false,
        }
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        self.inner.begin_attempt().await
    }

    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
        self.inner.head(document).await
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        self.inner.blob(version).await
    }

    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        self.inner.stage(request).await
    }

    async fn publish(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        self.inner.publish(attempt, candidate).await
    }

    async fn publish_batch(
        &self,
        operation_id: &str,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        if require_atomic {
            return Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC));
        }
        self.inner
            .publish_batch(operation_id, attempt, candidates, lineage, require_atomic)
            .await
    }

    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        self.inner.discard(attempt).await
    }

    async fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
        self.inner.lineage(operation_id).await
    }

    async fn write_lineage(&self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        self.inner.write_lineage(record).await
    }

    async fn changes(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        self.inner.changes(document).await
    }

    async fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        self.inner.log(from, to).await
    }

    async fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<DocumentDiff, KnowledgeError> {
        self.inner.diff(from, to).await
    }
}

// ---------------------------------------------------------------------------
// call sites
// ---------------------------------------------------------------------------

/// AC4: the writable reference provider passes all three groups.
#[tokio::test]
async fn memory_provider_passes_the_three_groups() {
    let store: Arc<dyn DocumentStore> = Arc::new(MemoryDocumentStore::new());
    seed_versions(store.as_ref()).await;
    let reader = MemoryReadBinding::new(Arc::clone(&store), Arc::new(LineCompiler));

    read_group(store.as_ref(), &reader).await;
    write_refusal_group(store.as_ref()).await;
    writable_publication_group(store.as_ref()).await;
}

/// AC4, AC9: the read-only provider passes the read and write-refusal groups and
/// is never handed a publication case.
#[tokio::test]
async fn read_only_provider_passes_read_and_write_refusal() {
    let inner: Arc<dyn DocumentStore> = Arc::new(MemoryDocumentStore::new());
    seed_versions(inner.as_ref()).await;
    // The plan's composition: the binding reads through the same store the
    // group is handed, so the read face is answered without a compiler-hosting
    // projection inside the read-only provider.
    let store: Arc<dyn DocumentStore> = Arc::new(ReadOnlyDocumentStore::new(inner));
    let reader = MemoryReadBinding::new(Arc::clone(&store), Arc::new(LineCompiler));

    read_group(store.as_ref(), &reader).await;
    write_refusal_group(store.as_ref()).await;
}

/// AC2: a provider written outside the defining crate, bound as `&dyn` through
/// all three traits, passes the same three groups.
#[tokio::test]
async fn external_provider_passes_the_three_groups() {
    let store = ExternalStore::default();
    seed_versions(&store).await;

    let documents: &dyn DocumentStore = &store;
    let reader: &dyn ReadBinding = &store;
    let compiler: &dyn Compiler = &store;
    assert_eq!(compiler.version(), "lines-1");

    read_group(documents, reader).await;
    write_refusal_group(documents).await;
    writable_publication_group(documents).await;
}

/// AC14: a provider that cannot publish atomically refuses a strict batch
/// before any write.
#[tokio::test]
async fn a_provider_without_atomic_publication_is_refused_before_any_write() {
    let inner: Arc<dyn DocumentStore> = Arc::new(MemoryDocumentStore::new());
    let store = NonAtomicStore { inner };
    writable_publication_group(&store).await;
}

/// The suite's fixture compiler itself: half-open spans over ATX headings.
#[test]
fn line_compiler_splits_atx_headings_into_half_open_spans() {
    let compilation = LineCompiler.compile(V2).expect("compile");
    assert!(compilation.violations.is_empty());
    assert_eq!(
        compilation
            .sections
            .iter()
            .map(|section| (section.id.as_str(), section.span.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("Alpha", 0..V2_BETA_OFFSET),
            ("Beta", V2_BETA_OFFSET..V2.len())
        ]
    );
    assert_eq!(compilation.outline, vec!["Alpha".to_owned(), "Beta".to_owned()]);

    let single = LineCompiler.compile(V1).expect("compile");
    assert_eq!(single.sections.len(), 1);
    assert_eq!(single.sections[0].span, 0..V1.len());
}
