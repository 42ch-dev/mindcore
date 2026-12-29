//! Ranked retrieval over one collection's projected section rows.
//!
//! The candidate list is decided by one statement and filtered before any score: the section's
//! document must be a fully indexed projection whose cursor names the document row beside it, the
//! section must be in the caller's admitted visible set, and a reserved hard-rule kind is removed.
//! Statistics are computed over those candidates only, so a row outside the set — another
//! collection, a stale cursor, a suppressed or unadmitted section, a rule — changes no visible
//! score and takes no cap slot. The per-document cap then truncates the list before scoring and
//! reports what it removed; it never refuses the query.
//!
//! Ranking is reciprocal-rank fusion (`mod-default-rrf`) of the lexical channel (BM25 over the
//! projected `section_index` token rows) and the optional vector channel (cosine over `vectors`
//! rows whose stored section fingerprint matches the current projected section, using the
//! caller's query vector under its pinned embedding identity). No provider is
//! called: without a query vector, or without a comparable row, the vector channel reports
//! [`ChannelReadiness::Unavailable`](mindcore_spi::retrieval::ChannelReadiness::Unavailable) and
//! the lexical ranking is fused alone. Ties break on document identity, then section position,
//! then section id, so the same rows and the same query give the same order in any process.
//!
//! shortcut: the vector channel scans the candidate rows instead of a partitioned index;
//! upgrade: adopt the accelerator form only behind its measured gate (HKX accelerator gate).

use std::cmp::Ordering;
use std::collections::BTreeMap;

use async_trait::async_trait;
use mindcore_spi::retrieval::{
    is_reserved_kind, ChannelReadiness, RetrievalCandidate, RetrievalChannel, RetrievalInput,
    RetrievalReadiness, RetrievalResponse, VectorQuery,
};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::Row;

use crate::connection::{ConnectionHandle, ConnectionLease};

use crate::vectors::{checked_components, decode_vector, identity_hash};

/// BM25's term-frequency saturation and length normalisation — the pairing `hybrid_scores` uses.
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
/// The reciprocal-rank constant of `mod-default-rrf`.
const RRF_K: f64 = 60.0;

/// One query's candidate query: the visible sections of one collection, with their tokens and
/// their optional vector row, in section order.
///
/// The joins are the projection's visibility predicate: a section is a candidate only while its
/// document's cursor still names that document's row and the index rows are ready. A rebuild
/// leaves no half-visible set, and a document another writer moved out of its cursor is not
/// ranked on rows the read discipline would re-index first.
///
/// `?2` asks for the vector bytes only when the query brings a vector: a lexical-only call never
/// loads a candidate's embedding. `?3` is the caller's admitted `(entry, version)` pairs, or NULL
/// for a caller that ranks a whole collection: when it is present the statement reads exactly
/// those documents, so a hidden or unauthorized row is never materialized, its tokens never move
/// the statistics and its vector is never loaded. `?4` is the query identity's canonical hash;
/// the join reads only that identity's partition, so a same-dimension row under another identity
/// is never loaded into the candidate row.
const CANDIDATES: &str = "\
SELECT s.entry_id, s.section_id, s.kind, s.byte_start, s.byte_end, s.span_digest, \
       d.path, d.version, si.tokens, \
       v.identity_hash, v.provider, v.model, v.model_version, v.dimensions, \
       CASE WHEN ?2 THEN v.embedding END AS embedding \
FROM sections s \
JOIN section_index si \
  ON si.collection = s.collection AND si.entry_id = s.entry_id \
 AND si.section_id = s.section_id \
JOIN documents d \
  ON d.collection = s.collection AND d.entry_id = s.entry_id \
JOIN projection_cursors c \
  ON c.collection = d.collection AND c.entry_id = d.entry_id \
LEFT JOIN vectors v \
  ON v.collection = s.collection AND v.entry_id = s.entry_id AND v.section_id = s.section_id \
 AND v.identity_hash = ?4 AND v.section_fingerprint = s.fingerprint \
WHERE s.collection = ?1 \
  AND c.index_ready = 1 \
  AND c.projected_version = d.version \
  AND c.projected_commit = d.commit_sha \
  AND c.compiler_version = d.compiler \
  AND (?3 IS NULL OR EXISTS ( \
        SELECT 1 FROM json_each(?3) AS pin \
         WHERE json_extract(pin.value, '$[0]') = s.entry_id \
           AND json_extract(pin.value, '$[1]') = d.version)) \
ORDER BY s.entry_id, s.byte_start, s.section_id";

/// The retrieval channel over one tenant's projection.
#[derive(Clone)]
pub struct SqliteRetrieval {
    connection: ConnectionHandle,
}

impl SqliteRetrieval {
    pub fn new(connection: ConnectionHandle) -> Self {
        Self { connection }
    }
}

/// Takes the store's one connection, or answers the shared refusal for a contended store.
async fn acquire(connection: &ConnectionHandle) -> SpokeResult<ConnectionLease> {
    match connection.acquire().await {
        Ok(lease) => SpokeResult::Ok(lease),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the store connection could not be acquired: {error}"),
            None,
        ),
    }
}

#[async_trait]
impl RetrievalChannel for SqliteRetrieval {
    async fn search(
        &self,
        collection: &str,
        input: &RetrievalInput,
    ) -> SpokeResult<RetrievalResponse> {
        search(&self.connection, collection, input, None).await
    }

    /// The candidate statement is bound to the admitted pairs: a row outside the set is not read,
    /// so its tokens cannot move the lexical statistics and its vector is never loaded.
    async fn search_admitted(
        &self,
        collection: &str,
        input: &RetrievalInput,
        pinned: &[(&str, u64)],
    ) -> SpokeResult<RetrievalResponse> {
        let pinned = match serde_json::to_string(pinned) {
            Ok(pinned) => pinned,
            Err(_) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    "the admitted set could not be rendered".to_owned(),
                    None,
                )
            }
        };
        search(&self.connection, collection, input, Some(&pinned)).await
    }
}

/// One scored candidate; `lexical` and `similarity` are each channel's own order.
struct Candidate {
    collection: String,
    entry_id: String,
    section_id: String,
    /// The section's byte start, the position tie-break inside one document.
    position: i64,
    byte_end: i64,
    span_digest: String,
    path: String,
    version: Option<u64>,
    /// Term frequencies and the section's token count.
    terms: BTreeMap<String, usize>,
    length: usize,
    lexical: f64,
    similarity: Option<f64>,
}

async fn search(
    connection: &ConnectionHandle,
    collection: &str,
    input: &RetrievalInput,
    pinned: Option<&str>,
) -> SpokeResult<RetrievalResponse> {
    // The query's own validity is the caller's answer, not the store's: it resolves before the
    // connection is asked for, so a contended store cannot turn it into a storage failure.
    if let Some(query) = &input.query {
        // The pair is the identity: a vector length that disagrees with its declared dimension
        // could never be compared to a stored row under that identity.
        if query.identity.dim == 0 || query.identity.dim != query.vector.len() {
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                format!(
                    "the query vector has {} components under a {}-dimension identity",
                    query.vector.len(),
                    query.identity.dim
                ),
                None,
            );
        }
        // A same-dimension query that is not a vector at all — a non-finite or all-zero one —
        // would rank rows on a meaningless cosine, so the codec's component rule decides before
        // any candidate row is read.
        if let SpokeResult::Reject(reject) = checked_components(&query.vector) {
            return SpokeResult::Reject(reject);
        }
    }
    let query_hash = match &input.query {
        Some(query) => match identity_hash(
            &query.identity.provider_id,
            &query.identity.model_id,
            &query.identity.model_version,
            query.identity.dim,
        ) {
            SpokeResult::Ok(hash) => Some(hash),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        },
        None => None,
    };
    let mut lease = match acquire(connection).await {
        SpokeResult::Ok(lease) => lease,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };

    let rows = match sqlx::query(CANDIDATES)
        .bind(collection)
        .bind(input.query.is_some())
        .bind(pinned)
        .bind(query_hash)
        .fetch_all(&mut *lease)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the retrieval candidates could not be read: {error}"),
                None,
            )
        }
    };

    let mut candidates = Vec::with_capacity(rows.len());
    let mut per_document: BTreeMap<&str, usize> = BTreeMap::new();
    let mut truncated = 0usize;
    for row in &rows {
        let kind: &str = row.get("kind");
        // The frame loads reserved kinds into their own slots; a procedure included: neither is
        // ever a candidate or a statistic.
        if is_reserved_kind(kind) {
            continue;
        }
        // Both identifiers stay borrowed from the row through admission and the cap, so a row the
        // caller does not admit costs no owned key.
        let entry_id: &str = row.get("entry_id");
        let section_id: &str = row.get("section_id");
        // The caller's admitted and suppression decision is the disclosure boundary: a section it
        // does not name is not returned, not counted, takes no cap slot and moves no statistic.
        if !input.visible.contains(entry_id, section_id) {
            continue;
        }
        let seen = per_document.entry(entry_id).or_insert(0);
        if *seen >= input.per_document_cap {
            truncated += 1;
            continue;
        }
        *seen += 1;

        let tokens: String = row.get("tokens");
        let (terms, length) = match serde_json::from_str::<BTreeMap<String, Vec<usize>>>(&tokens) {
            Ok(positions) => {
                let length = positions.values().map(Vec::len).sum();
                let terms = positions
                    .into_iter()
                    .map(|(term, positions)| (term, positions.len()))
                    .collect();
                (terms, length)
            }
            Err(error) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!(
                        "stored section tokens for {collection}/{entry_id}/{section_id} are not \
                         the encoded token set this layer writes: {error}"
                    ),
                    None,
                )
            }
        };

        let similarity = match &input.query {
            Some(query) => match vector_similarity(row, query) {
                SpokeResult::Ok(similarity) => similarity,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
            None => None,
        };

        candidates.push(Candidate {
            collection: collection.to_string(),
            entry_id: entry_id.to_string(),
            section_id: section_id.to_string(),
            position: row.get("byte_start"),
            byte_end: row.get("byte_end"),
            span_digest: row.get("span_digest"),
            path: row.get("path"),
            version: u64::try_from(row.get::<i64, _>("version")).ok(),
            terms,
            length,
            lexical: 0.0,
            similarity,
        });
    }

    lexical_scores(&mut candidates, &query_terms(&input.text));

    let mut lexical_rank: Vec<usize> = (0..candidates.len())
        .filter(|&index| candidates[index].lexical > 0.0)
        .collect();
    lexical_rank.sort_by(|&left, &right| {
        candidates[right]
            .lexical
            .total_cmp(&candidates[left].lexical)
            .then_with(|| section_order(&candidates[left], &candidates[right]))
    });

    let mut vector_rank: Vec<usize> = (0..candidates.len())
        .filter(|&index| candidates[index].similarity.is_some())
        .collect();
    vector_rank.sort_by(|&left, &right| {
        let left_score = candidates[left].similarity.unwrap_or_default();
        let right_score = candidates[right].similarity.unwrap_or_default();
        right_score
            .total_cmp(&left_score)
            .then_with(|| section_order(&candidates[left], &candidates[right]))
    });
    let vector = if vector_rank.is_empty() {
        ChannelReadiness::Unavailable
    } else {
        ChannelReadiness::Served
    };

    let mut fused = vec![0.0f64; candidates.len()];
    for (position, &index) in lexical_rank.iter().enumerate() {
        fused[index] += 1.0 / (RRF_K + (position + 1) as f64);
    }
    for (position, &index) in vector_rank.iter().enumerate() {
        fused[index] += 1.0 / (RRF_K + (position + 1) as f64);
    }
    let mut order: Vec<usize> = (0..candidates.len())
        .filter(|&index| fused[index] > 0.0)
        .collect();
    order.sort_by(|&left, &right| {
        fused[right]
            .total_cmp(&fused[left])
            .then_with(|| section_order(&candidates[left], &candidates[right]))
    });
    order.truncate(input.k);

    let candidates = order
        .into_iter()
        .map(|index| {
            let candidate = &candidates[index];
            let source_id = (!candidate.path.is_empty()).then(|| candidate.path.clone());
            let quote_span = match (
                u64::try_from(candidate.position).ok(),
                u64::try_from(candidate.byte_end).ok(),
            ) {
                (Some(byte_start), Some(byte_end))
                    if byte_end >= byte_start && !candidate.span_digest.is_empty() =>
                {
                    Some(serde_json::json!({
                        "byte_start": byte_start,
                        "byte_end": byte_end,
                        "span_digest": candidate.span_digest,
                    }))
                }
                _ => None,
            };
            RetrievalCandidate {
                collection: candidate.collection.clone(),
                entry_id: candidate.entry_id.clone(),
                section_id: candidate.section_id.clone(),
                score: fused[index],
                source_id,
                quote_span,
                version: candidate.version,
            }
        })
        .collect();
    SpokeResult::Ok(RetrievalResponse {
        candidates,
        readiness: RetrievalReadiness {
            lexical: ChannelReadiness::Served,
            vector,
            truncated,
        },
    })
}

/// One candidate's cosine under the query's pinned identity, or `None` when its row is stored
/// under another identity or has no vector. A stored row under another provider, model, version
/// or dimension is never compared or fused: two identities occupy different spaces even at equal
/// dimensions.
fn vector_similarity(
    row: &sqlx::sqlite::SqliteRow,
    query: &VectorQuery,
) -> SpokeResult<Option<f64>> {
    let stored_hash: Option<String> = match row.try_get("identity_hash") {
        Ok(stored_hash) => stored_hash,
        Err(error) => return storage("the vector identity hash could not be read", &error),
    };
    let expected_hash = match identity_hash(
        &query.identity.provider_id,
        &query.identity.model_id,
        &query.identity.model_version,
        query.identity.dim,
    ) {
        SpokeResult::Ok(hash) => hash,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let provider: Option<String> = match row.try_get("provider") {
        Ok(provider) => provider,
        Err(error) => return storage("the vector provider could not be read", &error),
    };
    let model: Option<String> = match row.try_get("model") {
        Ok(model) => model,
        Err(error) => return storage("the vector model could not be read", &error),
    };
    let model_version: Option<String> = match row.try_get("model_version") {
        Ok(model_version) => model_version,
        Err(error) => return storage("the vector model version could not be read", &error),
    };
    let dimensions: Option<i64> = match row.try_get("dimensions") {
        Ok(dimensions) => dimensions,
        Err(error) => return storage("the vector dimensions could not be read", &error),
    };
    let embedding: Option<Vec<u8>> = match row.try_get("embedding") {
        Ok(embedding) => embedding,
        Err(error) => return storage("the vector embedding could not be read", &error),
    };
    let comparable = stored_hash.as_deref() == Some(expected_hash.as_str())
        && provider.as_deref() == Some(query.identity.provider_id.as_str())
        && model.as_deref() == Some(query.identity.model_id.as_str())
        && model_version.as_deref() == Some(query.identity.model_version.as_str())
        && dimensions.and_then(|dimensions| usize::try_from(dimensions).ok())
            == Some(query.identity.dim);
    let (Some(embedding), true) = (embedding, comparable) else {
        return SpokeResult::Ok(None);
    };
    let stored = match decode_vector(&embedding, query.identity.dim) {
        SpokeResult::Ok(vector) => vector,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    SpokeResult::Ok(Some(cosine(&query.vector, &stored)))
}

/// BM25 over the candidate set only: `N`, the document frequencies and the average length all
/// come from `candidates`, so no hidden row moves a visible score.
fn lexical_scores(candidates: &mut [Candidate], terms: &[String]) {
    let count = candidates.len() as f64;
    if count == 0.0 || terms.is_empty() {
        return;
    }
    let total: usize = candidates.iter().map(|candidate| candidate.length).sum();
    let average = total as f64 / count;
    if average == 0.0 {
        return;
    }
    let has_single_cjk = terms
        .iter()
        .any(|term| mindcore_base::tokenize::is_single_cjk_term(term));
    let cjk_indices: Vec<Option<CjkCharCounts>> = candidates
        .iter()
        .map(|candidate| has_single_cjk.then(|| CjkCharCounts::from_terms(&candidate.terms)))
        .collect();
    for term in terms {
        let single_cjk = mindcore_base::tokenize::is_single_cjk_term(term)
            .then(|| term.chars().next())
            .flatten();
        let frequencies: Vec<usize> = candidates
            .iter()
            .zip(&cjk_indices)
            .map(|(candidate, cjk)| match (single_cjk, cjk) {
                (Some(ch), Some(index)) => index.frequency(ch),
                _ => candidate.terms.get(term).copied().unwrap_or(0),
            })
            .collect();
        let matching = frequencies.iter().filter(|&&freq| freq > 0).count() as f64;
        let idf = (1.0 + (count - matching + 0.5) / (matching + 0.5)).ln();
        for (candidate, &frequency) in candidates.iter_mut().zip(&frequencies) {
            if frequency == 0 {
                continue;
            }
            let frequency = frequency as f64;
            let length = candidate.length as f64;
            let denominator = frequency + BM25_K1 * (1.0 - BM25_B + BM25_B * length / average);
            candidate.lexical += idf * frequency * (BM25_K1 + 1.0) / denominator;
        }
    }
}

/// Pre-aggregated single-character CJK counts built in one pass over a candidate's token map.
struct CjkCharCounts {
    exact: BTreeMap<char, usize>,
    starts: BTreeMap<char, usize>,
    ends: BTreeMap<char, usize>,
}

impl CjkCharCounts {
    fn from_terms(terms: &BTreeMap<String, usize>) -> Self {
        let mut exact = BTreeMap::new();
        let mut starts = BTreeMap::new();
        let mut ends = BTreeMap::new();
        for (key, &count) in terms {
            let mut chars = key.chars();
            match (chars.next(), chars.next(), chars.next()) {
                (Some(ch), None, None) if mindcore_base::tokenize::is_cjk_ideograph(ch) => {
                    *exact.entry(ch).or_insert(0) += count;
                }
                (Some(first), Some(second), None) => {
                    if mindcore_base::tokenize::is_cjk_ideograph(first) {
                        *starts.entry(first).or_insert(0) += count;
                    }
                    if mindcore_base::tokenize::is_cjk_ideograph(second) {
                        *ends.entry(second).or_insert(0) += count;
                    }
                }
                _ => {}
            }
        }
        Self {
            exact,
            starts,
            ends,
        }
    }

    /// Conservative single-character CJK term frequency heuristic: `exact + max(starts, ends)`.
    ///
    /// Taking `max(starts, ends)` over bigrams avoids double-counting an interior character in a
    /// contiguous bigram run while keeping the estimate bounded by the section's token length;
    /// occurrences split across disjoint bigrams (one starting and one ending with `ch`) are
    /// therefore counted conservatively rather than summed.
    fn frequency(&self, ch: char) -> usize {
        let exact = self.exact.get(&ch).copied().unwrap_or(0);
        let starts = self.starts.get(&ch).copied().unwrap_or(0);
        let ends = self.ends.get(&ch).copied().unwrap_or(0);
        exact + starts.max(ends)
    }
}

/// The deterministic tie-break: document identity, then section position, then section id.
fn section_order(left: &Candidate, right: &Candidate) -> Ordering {
    left.entry_id
        .cmp(&right.entry_id)
        .then_with(|| left.position.cmp(&right.position))
        .then_with(|| left.section_id.cmp(&right.section_id))
}

/// The query's terms, in first-seen order and lowercased — the token rule the projection applies,
/// capped at [`mindcore_base::tokenize::MAX_QUERY_TERMS`].
fn query_terms(query: &str) -> Vec<String> {
    let mut terms = mindcore_base::tokenize::query_terms(query);
    terms.truncate(mindcore_base::tokenize::MAX_QUERY_TERMS);
    terms
}

fn cosine(left: &[f32], right: &[f32]) -> f64 {
    let mut dot = 0.0f64;
    let mut left_norm = 0.0f64;
    let mut right_norm = 0.0f64;
    for (left, right) in left.iter().zip(right) {
        let left = f64::from(*left);
        let right = f64::from(*right);
        dot += left * right;
        left_norm += left * left;
        right_norm += right * right;
    }
    if left_norm == 0.0 || right_norm == 0.0 {
        return 0.0;
    }
    (dot / (left_norm.sqrt() * right_norm.sqrt())).clamp(-1.0, 1.0)
}

fn storage<T>(context: &str, error: &sqlx::Error) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_char_counts_matches_conservative_tf_heuristic() {
        let mut terms = BTreeMap::new();
        terms.insert("中".to_owned(), 1);
        terms.insert("中文".to_owned(), 2);
        terms.insert("语中".to_owned(), 3);
        terms.insert("人人".to_owned(), 2);
        let counts = CjkCharCounts::from_terms(&terms);
        // exact(1) + max(starts=2, ends=3) = 4
        assert_eq!(counts.frequency('中'), 4);
        // repeated identical ideograph in one bigram is counted once per occurrence, not doubled
        assert_eq!(counts.frequency('人'), 2);
        assert_eq!(counts.frequency('文'), 2);
        assert_eq!(counts.frequency('语'), 3);
        assert_eq!(counts.frequency('无'), 0);
    }

    #[test]
    fn query_terms_caps_at_max_query_terms() {
        let query = (0..200)
            .map(|i| format!("term{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let terms = query_terms(&query);
        assert_eq!(terms.len(), mindcore_base::tokenize::MAX_QUERY_TERMS);
        assert_eq!(terms.first().map(String::as_str), Some("term0"));
    }
}
