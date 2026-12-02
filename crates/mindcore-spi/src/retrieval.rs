//! The retrieval channel contract the frame consumes: one query over one collection's projected
//! section rows.
//!
//! The channel ranks the visible candidate set and nothing else. A candidate is identified by
//! `(collection, entry_id, section_id)` and carries no `DocumentRef`: a ranked section is not yet a
//! routing target, and qualified document references arrive with the admitted read set (S6), not
//! here. The caller admits the scope and names the admitted primary collection, so a query can
//! return nothing outside it.

use async_trait::async_trait;
use spoke_operations::SpokeResult;

/// The reserved hard-rule section kinds, loaded whole by the frame and never ranked (HCR).
pub const HARD_RULE_KINDS: [&str; 2] = ["rule", "rule.waivable"];

/// The reserved hard-rule Fact `entry_type` (HCR).
pub const HARD_RULE_ENTRY_TYPE: &str = "rule";

/// One retrieval query, in the shape the frame supplies it.
#[derive(Clone, Debug, PartialEq)]
pub struct RetrievalInput {
    /// The query text the lexical channel tokenises.
    pub text: String,
    /// The query embedding. `None` skips the vector channel, and the lexical ranking is fused
    /// alone.
    pub query_vec: Option<Vec<f32>>,
    /// How many candidates the fused ranking returns.
    pub k: usize,
    /// The most sections one document may contribute to the candidate list. It is applied before
    /// any score, and what it removes is reported rather than refused.
    pub per_document_cap: usize,
}

/// One ranked section.
#[derive(Clone, Debug, PartialEq)]
pub struct RetrievalCandidate {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
    /// The fused reciprocal-rank score; a channel's own score is never exposed.
    pub score: f64,
}

/// Whether one channel served a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelReadiness {
    /// The channel ranked the visible candidate set.
    Served,
    /// The channel has nothing to rank for this query — no `query_vec`, or no vector row.
    Unavailable,
}

/// What a query reports beside its candidates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetrievalReadiness {
    pub lexical: ChannelReadiness,
    pub vector: ChannelReadiness,
    /// How many candidates the per-document cap removed before scoring.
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
/// No provider sits on this path: the caller supplies `query_vec` when it has one. A query
/// without it is served lexically and reports the vector channel [`ChannelReadiness::Unavailable`],
/// so the same inputs give the same order without a model call.
#[async_trait]
pub trait RetrievalChannel: Send + Sync {
    /// Rank `collection`'s visible sections against `input`.
    async fn search(
        &self,
        collection: &str,
        input: &RetrievalInput,
    ) -> SpokeResult<RetrievalResponse>;
}
