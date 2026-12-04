//! Container derivation — a collection, domain or folder view as a function of its canonical path
//! and the child documents visible under the caller's scope (`derived-views-and-review.md` §2.1,
//! §2.2).
//!
//! There is no folder descriptor, no folder commit, no mandatory parent version and no
//! collection-wide sequence, and the derivation itself stores nothing: a rebuild from document heads
//! reproduces the same path, the same children and the same constraints. [`Derivation::of`] is the
//! whole rule and performs no I/O; [`derive`] is the read half, which compiles each named version
//! and hands the declared metadata to the rule. Only the cache identity below is stored.
//!
//! **Order** (§2.2): the visible child set, then the path-derived metadata and the constraints the
//! children declare, then the deterministic summary — a function of the two before it, with no model
//! input. An optional model abstract would come after, and its absence changes nothing; none is
//! computed here.
//!
//! **The cache identity** (§2.3) is composed here, from the derivation and the admitted binding, and
//! stored in `container_cache_keys`; the `ReadBinding` seam stays untouched (compass D15). The
//! fingerprint is a member of that identity and of no response: a key composed at one privilege is
//! a different key at another, so a prewarmed view never answers a caller the view was not computed
//! for.
//!
//! **A child is a direct child.** A document belongs to the container whose path is its own declared
//! path minus its last segment, so a view names one level and never enumerates a subtree. A version
//! whose bytes declare no path, or whose metadata block violates a rule, is under no path at all.
//!
//! **Declared constraints.** The canonical grammar's metadata keys are closed to `canonical_path`,
//! `summary`, `kind` and `tags` (`crates/mindcore-knowledge/src/metadata.rs:16-18`), and no
//! declared-constraint extension exists in the tree. Nothing is invented here: the constraints are
//! the declarations the children themselves carry, and `kind` is the one single-valued declaration.
//! A visible set that agrees on it collapses to one entry; a set that does not is reported as a
//! conflict, because reporting one child's value would invent a container constraint that no
//! document declares. `tags` are labels rather than declarations, so they feed the summary only.

use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use sqlx::SqlitePool;

use mindcore_base::ir::MemoryGrantRow;
use mindcore_knowledge::compiler;
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion, KnowledgeError};
use mindcore_sqlite::derived_views::{read_cache_identity, write_cache_identity, CacheIdentity};
use serde_json::{json, Value};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};

use crate::admission::live_grant;

/// One visible child: the version the caller named and the metadata that version declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Child {
    pub document: DocumentRef,
    pub version: u64,
    /// The canonical path the version declares.
    pub path: String,
    pub kind: Option<String>,
    pub tags: Vec<String>,
}

/// One declaration the visible children carry, gathered across the set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Constraint {
    /// One value and every child declaring it: equal declarations collapse here.
    Agreed {
        key: String,
        value: String,
        documents: Vec<DocumentRef>,
    },
    /// One key the children declare with more than one value, each value with the children that
    /// declare it. Reported, never resolved: a container that picks one child's value would
    /// manufacture a constraint the documents do not declare.
    Conflicted {
        key: String,
        values: BTreeMap<String, Vec<DocumentRef>>,
    },
}

/// The container's path-derived metadata: its own address, never a stored descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub path: String,
    /// The path without its last segment; `None` for a top-level container.
    pub parent: Option<String>,
    /// The path's last segment.
    pub name: String,
    /// The path's segment count.
    pub depth: usize,
}

/// What one container view is: its visible child set, its path-derived metadata, the constraints its
/// children declare and a deterministic summary. Nothing is stored, and the same inputs always
/// produce this value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Derivation {
    pub metadata: Metadata,
    /// The visible children, ascending by `(collection, entry_id)`.
    pub children: Vec<Child>,
    pub constraints: Vec<Constraint>,
    pub summary: String,
}

impl Derivation {
    /// The derivation, from the canonical path and the children the caller's scope may see.
    ///
    /// Pure and total: no store, no pool and no clock, so the same inputs derive the same value and
    /// every child the caller names either sits under `path` or is not in the set.
    pub fn of(path: &str, children: &[Child]) -> Self {
        let mut visible: Vec<Child> = children
            .iter()
            .filter(|child| under(path, &child.path))
            .cloned()
            .collect();
        visible.sort_by(|left, right| {
            (&left.document.collection, &left.document.entry_id)
                .cmp(&(&right.document.collection, &right.document.entry_id))
        });
        let constraints = constraints(&visible);
        let summary = summary(path, &visible, &constraints);
        Self {
            metadata: Metadata::of(path),
            children: visible,
            constraints,
            summary,
        }
    }
}

/// The admitted binding a container read runs under: the tenant, the principal and the grant rows
/// `MindKnowledgePort::admit`'s caller was authorized by.
///
/// The `ReadBinding` seam cannot compose this (compass D15): `ReadScope` names a Mind and a
/// collection and is not a proof of admission, so it carries no caller to fingerprint.
pub struct Binding<'a> {
    pub tenant: &'a str,
    pub principal: &'a str,
    pub grants: &'a [MemoryGrantRow],
}

impl Binding<'_> {
    /// The authorization fingerprint: the tenant, the principal of the admitted binding, and every
    /// live grant row with **every** field the coverage predicate reads, canonically ordered by
    /// grant id.
    ///
    /// The row's own `space_id` and `principal_id` are fingerprinted, not just the binding's: the
    /// predicate rejects a row naming another principal or another space, so two grant sets that
    /// differ only there authorize the same read and must compose the same key. Fingerprinting the
    /// rows as they are also makes the omission question moot — a row carrying a foreign principal
    /// moves the fingerprint, and a caller who reads another tenant or principal moves it too.
    ///
    /// Liveness reuses [`live_grant`], the predicate the coverage check applies, so the two cannot
    /// drift. It is a server-side value: a column of `container_cache_keys` and of no response.
    fn fingerprint(&self) -> String {
        let now = Utc::now();
        let live: BTreeMap<&str, Value> = self
            .grants
            .iter()
            .filter(|grant| live_grant(grant, now))
            .map(|grant| {
                let body = json!([
                    grant.space_id.as_str(),
                    grant.principal_id.as_str(),
                    grant.subject_id.as_ref().map(|id| id.as_str()),
                    grant.capabilities,
                    grant
                        .context_ids
                        .iter()
                        .map(|id| id.as_str())
                        .collect::<Vec<_>>(),
                    grant.shared_access,
                    grant.expires_at,
                    grant.revision,
                ]);
                (grant.grant_id.as_str(), body)
            })
            .collect();
        digest(
            &json!([
                "mindcore/authorization/1",
                self.tenant,
                self.principal,
                live
            ])
            .to_string(),
        )
    }
}

impl Derivation {
    /// The cache identity of this view under `binding` (§2.3): the visible child set and their
    /// versions, the path-derived metadata, the authorization fingerprint and the compiler version.
    ///
    /// Two identities differ exactly when one of those four does, so a view prewarmed at one
    /// privilege is never read at another. The summary is deliberately not a member: it repeats the
    /// children and their versions, and a member that repeats another would keep the key stable
    /// after the member it repeats moved.
    pub fn identity(&self, binding: &Binding<'_>) -> CacheIdentity {
        self.identity_at(binding, compiler::VERSION)
    }

    /// The identity at an explicit compiler version: the fourth member, named so a test can hold the
    /// other three fixed and prove a compiler bump alone moves the key.
    pub fn identity_at(&self, binding: &Binding<'_>, compiler_version: &str) -> CacheIdentity {
        let children: Vec<Value> = self
            .children
            .iter()
            .map(|child| {
                json!({
                    "collection": child.document.collection,
                    "entry_id": child.document.entry_id,
                    "version": child.version,
                })
            })
            .collect();
        let metadata = json!({
            "path": self.metadata.path,
            "parent": self.metadata.parent,
            "name": self.metadata.name,
            "depth": self.metadata.depth,
        });
        let fingerprint = binding.fingerprint();
        let identity = digest(
            &json!([
                Value::Array(children.clone()),
                metadata.clone(),
                fingerprint,
                compiler_version
            ])
            .to_string(),
        );
        CacheIdentity {
            identity,
            path: self.metadata.path.clone(),
            visible_children: Value::Array(children),
            metadata,
            authorization_fingerprint: fingerprint,
            compiler_version: compiler_version.to_string(),
        }
    }
}

/// The view cached under `binding`, or `None`: the keyed lookup (§2.3).
///
/// A view composed for another privilege, another child set, another version or another compiler
/// composes another identity and therefore misses here. A hit answers the row, never a wire shape:
/// the fingerprint it carries stays server-side.
pub async fn cached(
    pool: &SqlitePool,
    derivation: &Derivation,
    binding: &Binding<'_>,
) -> SpokeResult<Option<CacheIdentity>> {
    read_cache_identity(pool, &derivation.identity(binding).identity).await
}

/// Prewarms the cache under `binding`, answering the identity it wrote: the write half of the same
/// composition `cached` reads with.
pub async fn remember(
    pool: &SqlitePool,
    derivation: &Derivation,
    binding: &Binding<'_>,
) -> SpokeResult<CacheIdentity> {
    let identity = derivation.identity(binding);
    match write_cache_identity(pool, &identity).await {
        SpokeResult::Ok(()) => SpokeResult::Ok(identity),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// BLAKE3-128 in the lowercase hex width every digest in this repository uses.
fn digest(bytes: &str) -> String {
    blake3::hash(bytes.as_bytes()).to_hex()[..32].to_string()
}

/// Reads the named versions and derives the container their declared paths place under `path`.
///
/// The caller names only the documents its admitted scope may see — admission is the protocol
/// adapter's (D15), so visibility is already applied and nothing here re-admits. One blob read per
/// named version and no store write. A version the store does not hold refuses the derivation rather
/// than quietly deriving a set the caller did not name; a version whose bytes declare no usable
/// metadata block is simply under no path.
pub async fn derive(
    store: &GitDocumentStore,
    path: &str,
    visible: &[DocumentVersion],
) -> SpokeResult<Derivation> {
    let mut children = Vec::with_capacity(visible.len());
    for version in visible {
        let bytes = match store.blob(version).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return store_refusal(
                    &format!(
                        "version {} of {}:{} could not be read",
                        version.version, version.document.collection, version.document.entry_id
                    ),
                    &error,
                );
            }
        };
        // The card, or none: a document whose block is absent or violates a rule declares no path
        // and so is reachable under no container.
        let Some(card) = compiler::compile(&bytes).metadata else {
            continue;
        };
        children.push(Child {
            document: version.document.clone(),
            version: version.version,
            path: card.canonical_path,
            kind: card.kind,
            tags: card.tags,
        });
    }
    SpokeResult::Ok(Derivation::of(path, &children))
}

impl Metadata {
    /// The metadata the path itself gives, with no child read.
    pub(crate) fn of(path: &str) -> Self {
        let (parent, name) = match path.rsplit_once('/') {
            Some((parent, name)) => (Some(parent.to_string()), name.to_string()),
            None => (None, path.to_string()),
        };
        Self {
            path: path.to_string(),
            parent,
            name,
            depth: path.split('/').count(),
        }
    }
}

/// Whether `child` sits directly below `container`: one more segment, never the container itself and
/// never a grandchild.
fn under(container: &str, child: &str) -> bool {
    child
        .strip_prefix(container)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
}

/// The declarations the visible children carry.
fn constraints(children: &[Child]) -> Vec<Constraint> {
    // One key today: `kind` is the canonical metadata grammar's only single-valued declaration, so
    // it is the one declaration two children can contradict.
    let mut declared: BTreeMap<&str, Vec<DocumentRef>> = BTreeMap::new();
    for child in children {
        if let Some(kind) = &child.kind {
            declared
                .entry(kind.as_str())
                .or_default()
                .push(child.document.clone());
        }
    }
    match declared.len() {
        0 => Vec::new(),
        1 => {
            let (value, documents) = declared.into_iter().next().expect("one value");
            vec![Constraint::Agreed {
                key: "kind".to_string(),
                value: value.to_string(),
                documents,
            }]
        }
        _ => vec![Constraint::Conflicted {
            key: "kind".to_string(),
            values: declared
                .into_iter()
                .map(|(value, documents)| (value.to_string(), documents))
                .collect(),
        }],
    }
}

/// The deterministic summary: the visible set and its declarations, named, with no model input.
fn summary(path: &str, children: &[Child], constraints: &[Constraint]) -> String {
    if children.is_empty() {
        return format!("{path}: no visible child");
    }
    let versions = children
        .iter()
        .map(|child| format!("{}@{}", child.document.entry_id, child.version))
        .collect::<Vec<_>>();
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for child in children {
        if let Some(kind) = &child.kind {
            *kinds.entry(kind.as_str()).or_default() += 1;
        }
    }
    let tags: BTreeSet<&str> = children
        .iter()
        .flat_map(|child| child.tags.iter().map(String::as_str))
        .collect();
    let mut parts = vec![
        format!("{} document(s)", children.len()),
        format!("versions {}", joined(versions)),
        format!(
            "kinds {}",
            joined(
                kinds
                    .into_iter()
                    .map(|(kind, count)| format!("{kind}={count}"))
                    .collect(),
            )
        ),
        format!(
            "tags {}",
            joined(tags.into_iter().map(str::to_string).collect())
        ),
    ];
    let conflicts: Vec<&str> = constraints
        .iter()
        .filter_map(|constraint| match constraint {
            Constraint::Agreed { .. } => None,
            Constraint::Conflicted { key, .. } => Some(key.as_str()),
        })
        .collect();
    if !conflicts.is_empty() {
        parts.push(format!(
            "conflicts {}",
            joined(conflicts.into_iter().map(str::to_string).collect(),)
        ));
    }
    format!("{path}: {}", parts.join("; "))
}

/// A list, or `-` when there is none, so a summary never carries a bare trailing member name.
fn joined(items: Vec<String>) -> String {
    if items.is_empty() {
        "-".to_string()
    } else {
        items.join(" ")
    }
}

fn store_refusal<T>(context: &str, error: &KnowledgeError) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child(collection: &str, entry_id: &str, version: u64, path: &str) -> Child {
        Child {
            document: DocumentRef {
                collection: collection.to_string(),
                entry_id: entry_id.to_string(),
            },
            version,
            path: path.to_string(),
            kind: None,
            tags: Vec::new(),
        }
    }

    /// The path selects the children and names the container's own metadata: direct children only,
    /// and two different paths derive different containers even from the same children.
    #[test]
    fn the_path_selects_direct_children_and_names_the_container() {
        let children = [
            child("c", "spec.alpha", 1, "spec/spec.alpha"),
            child("c", "spec.beta", 3, "spec/spec.beta"),
            child("c", "spec.inner", 1, "spec/inner/spec.inner"),
            child("c", "other.gamma", 2, "other/other.gamma"),
        ];
        let derived = Derivation::of("spec", &children);
        assert_eq!(
            derived
                .children
                .iter()
                .map(|child| child.document.entry_id.as_str())
                .collect::<Vec<_>>(),
            ["spec.alpha", "spec.beta"],
            "a grandchild and a sibling container's child are not this container's children"
        );
        assert_eq!(derived.metadata.name, "spec");
        assert_eq!(derived.metadata.parent.as_deref(), None);
        assert_eq!(derived.metadata.depth, 1);

        // Mutation: ignoring the path would derive the same container under every name.
        let nested = Derivation::of("spec/inner", &children);
        assert_eq!(
            nested
                .children
                .iter()
                .map(|child| child.document.entry_id.as_str())
                .collect::<Vec<_>>(),
            ["spec.inner"]
        );
        assert_eq!(nested.metadata.parent.as_deref(), Some("spec"));
        assert_eq!(nested.metadata.depth, 2);
        assert_ne!(nested, derived);

        // The container itself is not its own child.
        let self_document = [child("c", "spec", 1, "spec")];
        assert!(Derivation::of("spec", &self_document).children.is_empty());
    }

    /// One declaration collapses across the children; two values on one key are a reported
    /// conflict, never one child's value silently picked.
    #[test]
    fn agreeing_children_collapse_and_disagreeing_children_are_a_conflict() {
        let mut policy = child("c", "spec.alpha", 1, "spec/spec.alpha");
        policy.kind = Some("policy".to_string());
        let mut second_policy = child("c", "spec.beta", 1, "spec/spec.beta");
        second_policy.kind = Some("policy".to_string());
        let agreed = Derivation::of("spec", &[policy.clone(), second_policy.clone()]);
        assert_eq!(
            agreed.constraints,
            vec![Constraint::Agreed {
                key: "kind".to_string(),
                value: "policy".to_string(),
                documents: vec![policy.document.clone(), second_policy.document.clone(),],
            }],
            "two children declaring one constraint are one entry"
        );

        let mut note = child("c", "spec.gamma", 1, "spec/spec.gamma");
        note.kind = Some("note".to_string());
        let conflicted = Derivation::of("spec", &[policy, second_policy, note]);
        assert_eq!(
            conflicted.constraints,
            vec![Constraint::Conflicted {
                key: "kind".to_string(),
                values: BTreeMap::from([
                    (
                        "note".to_string(),
                        vec![DocumentRef {
                            collection: "c".to_string(),
                            entry_id: "spec.gamma".to_string(),
                        }],
                    ),
                    (
                        "policy".to_string(),
                        vec![
                            DocumentRef {
                                collection: "c".to_string(),
                                entry_id: "spec.alpha".to_string(),
                            },
                            DocumentRef {
                                collection: "c".to_string(),
                                entry_id: "spec.beta".to_string(),
                            },
                        ],
                    ),
                ]),
            }],
            "both values are named, and no value is picked"
        );
        assert!(
            conflicted.summary.contains("conflicts kind"),
            "the summary names the conflict: {}",
            conflicted.summary
        );
    }

    /// The derivation is a pure function of its inputs: the same inputs derive the same value, and
    /// dropping a child or changing a version changes it.
    #[test]
    fn the_derivation_is_a_pure_function_of_its_inputs() {
        let mut first = child("c", "spec.alpha", 1, "spec/spec.alpha");
        first.kind = Some("policy".to_string());
        first.tags = vec!["retention".to_string()];
        let second = child("c", "spec.beta", 2, "spec/spec.beta");
        let derived = Derivation::of("spec", &[first.clone(), second.clone()]);
        assert_eq!(
            Derivation::of("spec", &[first.clone(), second.clone()]),
            derived,
            "the same inputs derive the same value"
        );
        assert_ne!(
            Derivation::of("spec", &[first.clone()]),
            derived,
            "dropping a child changes the derivation"
        );
        let mut moved = second.clone();
        moved.version = 3;
        assert_ne!(
            Derivation::of("spec", &[first, moved]),
            derived,
            "a changed child version changes the derivation (its summary line is asserted directly \
             by `a_child_version_change_changes_the_derived_summary`)"
        );
    }
}
