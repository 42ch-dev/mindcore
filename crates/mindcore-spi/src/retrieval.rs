//! The retrieval channel contract the frame consumes: one query over one collection's projected
//! section rows.
//!
//! The channel ranks the admitted visible set and nothing else. Production generates that set and
//! rule suppression together from the authenticated tenant's admission and lineage, so a section
//! it does not name can never be returned, counted, capped or scored.
//! A candidate is identified by `(collection, entry_id, section_id)` and carries no `DocumentRef`:
//! a ranked section is not yet a routing target, and qualified document references arrive with the
//! admitted read set (S6), not here. The caller also names the admitted primary collection, so a
//! query can return nothing outside it.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use spoke_operations::SpokeResult;

use crate::EmbeddingIdentity;

/// The reserved hard-rule section kinds, loaded whole by the frame and never ranked (HCR).
pub const HARD_RULE_KINDS: [&str; 2] = ["rule", "rule.waivable"];

/// The reserved hard-rule Fact `entry_type` (HCR).
pub const HARD_RULE_ENTRY_TYPE: &str = "rule";

/// The reserved soft-procedure section kind (SPS).
pub const PROCEDURE_KIND: &str = "procedure";

/// Whether `kind` is loaded into its own `M1` part rather than ranked into `M2`.
pub fn is_reserved_kind(kind: &str) -> bool {
    HARD_RULE_KINDS.contains(&kind) || kind == PROCEDURE_KIND
}

/// The caller's decision for one reserved-kind section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suppression {
    /// Admitted and not suppressed: the rule applies.
    Applicable,
    /// Not disclosed, or retired by a valid successor: the rule is not loaded.
    Suppressed,
    /// Suppression cannot be decided: the rule is not applicable and is reported instead.
    Conflict,
}

/// The caller's section-level admission and suppression decision for the narrow reader.
///
/// Production supplies the authenticated tenant's disclosed inventory and suppression index.
/// An absent section is suppressed; a refused decision refuses the whole load.
#[async_trait]
pub trait RuleSuppression: Send + Sync {
    async fn decide(
        &self,
        collection: &str,
        entry_id: &str,
        section_id: &str,
    ) -> SpokeResult<Suppression>;
}

/// One rule document's authoritative published head.
///
/// The version is the document's own and the commit is the store's: a cursor and document row
/// that agree at one version can still both name a commit that is no longer the head's, so
/// freshness is decided on the pair, never on the version alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleHead {
    pub version: u64,
    pub commit: String,
}

/// The published head of one document, as the caller knows it.
///
/// A document row and its projection cursor can fall behind the published head together, so their
/// agreement does not prove freshness. An applicable rule compiled from a version or commit other
/// than this head is refused, never served. `Ok(None)` is the state "no live published head" — the
/// document is absent or tombstoned — and is distinct from a refusal, which means the head could
/// not be read. A document with no live head cannot carry a rule; a procedure is named and skipped
/// instead (SPS).
#[async_trait]
pub trait RuleVersionFence: Send + Sync {
    async fn head(&self, collection: &str, entry_id: &str) -> SpokeResult<Option<RuleHead>>;
}

/// The sections one query may disclose, as the serving face decided them.
///
/// A section is named by its document (`entry_id`) and its `section_id` inside the query's
/// collection. Membership is the admission **and** suppression decision: a section the caller is
/// not admitted to, or one a valid successor suppresses, is absent. The set is fail-closed — the
/// empty set discloses nothing — so a caller that has not computed it gets no result rather than a
/// collection-wide one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VisibleSet {
    sections: BTreeMap<String, BTreeSet<String>>,
}

impl VisibleSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Admit one section of one document.
    pub fn admit(&mut self, entry_id: impl Into<String>, section_id: impl Into<String>) {
        self.sections
            .entry(entry_id.into())
            .or_default()
            .insert(section_id.into());
    }

    /// Whether this query may disclose the section.
    pub fn contains(&self, entry_id: &str, section_id: &str) -> bool {
        self.sections
            .get(entry_id)
            .is_some_and(|sections| sections.contains(section_id))
    }

    pub fn len(&self) -> usize {
        self.sections.values().map(BTreeSet::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }
}

impl FromIterator<(String, String)> for VisibleSet {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(items: I) -> Self {
        let mut visible = Self::new();
        for (entry_id, section_id) in items {
            visible.admit(entry_id, section_id);
        }
        visible
    }
}

/// The query embedding and the identity it was produced under.
///
/// The pair travels together so a vector is never compared outside the identity that produced it:
/// a stored row is comparable only when its provider, model, model version and dimension all equal
/// this identity's.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorQuery {
    pub vector: Vec<f32>,
    pub identity: EmbeddingIdentity,
}

/// One retrieval query, in the shape the frame supplies it.
#[derive(Clone, Debug, PartialEq)]
pub struct RetrievalInput {
    /// The query text the lexical channel tokenises.
    pub text: String,
    /// The query embedding. `None` skips the vector channel, and the lexical ranking is fused
    /// alone.
    pub query: Option<VectorQuery>,
    /// How many candidates the fused ranking returns.
    pub k: usize,
    /// The most sections one document may contribute to the candidate list. It is applied before
    /// any score, and what it removes is reported rather than refused.
    pub per_document_cap: usize,
    /// The sections this query may disclose; nothing outside it is a candidate.
    pub visible: VisibleSet,
}

/// One ranked section.
#[derive(Clone, Debug, PartialEq)]
pub struct RetrievalCandidate {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
    /// The fused reciprocal-rank score; a channel's own score is never exposed.
    pub score: f64,
    /// The projected source document path, when available.
    pub source_id: Option<String>,
    /// The section's half-open byte range and digest in the projected source document.
    pub quote_span: Option<serde_json::Value>,
    /// The projected document version carrying this section.
    pub version: Option<u64>,
}

/// Whether one channel served a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelReadiness {
    /// The channel ranked the visible candidate set.
    Served,
    /// The channel has nothing to rank for this query — no query vector, or no vector row under
    /// the query's identity.
    Unavailable,
}

/// What a query reports beside its candidates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetrievalReadiness {
    pub lexical: ChannelReadiness,
    pub vector: ChannelReadiness,
    /// How many admitted candidates the per-document cap removed before scoring.
    pub truncated: usize,
}

/// One query's answer: the fused top `k` and the channels' readiness.
#[derive(Clone, Debug, PartialEq)]
pub struct RetrievalResponse {
    pub candidates: Vec<RetrievalCandidate>,
    pub readiness: RetrievalReadiness,
}

/// The ranking channel one query runs over one collection.
///
/// No provider sits on this path: the caller supplies the query embedding and its identity when
/// it has one. A query without it is served lexically and reports the vector channel
/// [`ChannelReadiness::Unavailable`], so the same inputs give the same order without a model call.
#[async_trait]
pub trait RetrievalChannel: Send + Sync {
    /// Rank `collection`'s admitted sections against `input`.
    async fn search(
        &self,
        collection: &str,
        input: &RetrievalInput,
    ) -> SpokeResult<RetrievalResponse>;

    /// The same ranking bound to the caller's admitted `(entry, version)` pairs. A channel that can
    /// push the set into its candidate statement must do so: a row outside it that is read and
    /// dropped later still moves the lexical statistics, takes a cap slot and loads its vector.
    /// The default forwards to [`Self::search`], for a channel whose rows are already bounded.
    async fn search_admitted(
        &self,
        collection: &str,
        input: &RetrievalInput,
        pinned: &[(&str, u64)],
    ) -> SpokeResult<RetrievalResponse> {
        let _ = pinned;
        self.search(collection, input).await
    }
}
