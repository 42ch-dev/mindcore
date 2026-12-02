//! Ranked retrieval over one collection's projected section rows.
//!
//! The candidate list is decided by one statement and filtered before any score: the section's
//! document must be a fully indexed projection whose cursor names the document row beside it, and
//! a reserved hard-rule kind is removed. Statistics are computed over those candidates only, so a
//! row outside the set — another collection, a stale cursor, a rule — changes no visible score.
//! The per-document cap then truncates the list before scoring and reports what it removed; it
//! never refuses the query.
//!
//! Ranking is reciprocal-rank fusion (`mod-default-rrf`) of the lexical channel (BM25 over the
//! projected `section_index` token rows) and the optional vector channel (cosine over `vectors`
//! rows, using the caller's `query_vec`). No provider is called: without a `query_vec`, or without
//! a vector row to compare, the vector channel reports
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
    ChannelReadiness, RetrievalCandidate, RetrievalChannel, RetrievalInput, RetrievalReadiness,
    RetrievalResponse, HARD_RULE_KINDS,
};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::{Row, SqlitePool};

use crate::vectors::decode_vector;

/// BM25's term-frequency saturation and length normalisation — the pairing `hybrid_scores` uses.
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
/// The reciprocal-rank constant of `mod-default-rrf`.
const RRF_K: f64 = 60.0;

/// One query's candidate query: the visible sections of one collection, with their tokens and
/// their optional vector row, in section order.
///
/// The joins are the visible-candidate predicate: a section is a candidate only while its
/// document's cursor still names that document's row and the index rows are ready. A rebuild
/// leaves no half-visible set, and a document another writer moved out of its cursor is not
/// ranked on rows the read discipline would re-index first.
const CANDIDATES: &str = "\
SELECT s.collection, s.entry_id, s.section_id, s.kind, s.byte_start, si.tokens, \
       v.dimensions, v.embedding \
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
WHERE s.collection = ?1 \
  AND c.index_ready = 1 \
  AND c.projected_version = d.version \
  AND c.projected_commit = d.commit_sha \
  AND c.compiler_version = d.compiler \
ORDER BY s.entry_id, s.byte_start, s.section_id";

/// The retrieval channel over one tenant's projection.
#[derive(Clone, Debug)]
pub struct SqliteRetrieval {
    pool: SqlitePool,
}

impl SqliteRetrieval {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl RetrievalChannel for SqliteRetrieval {
    async fn search(
        &self,
        collection: &str,
        input: &RetrievalInput,
    ) -> SpokeResult<RetrievalResponse> {
        search(&self.pool, collection, input).await
    }
}

/// One scored candidate; `lexical` and `similarity` are each channel's own order.
struct Candidate {
    collection: String,
    entry_id: String,
    section_id: String,
    /// The section's byte start, the position tie-break inside one document.
    position: i64,
    /// Term frequencies and the section's token count.
    terms: BTreeMap<String, usize>,
    length: usize,
    lexical: f64,
    similarity: Option<f64>,
}

async fn search(
    pool: &SqlitePool,
    collection: &str,
    input: &RetrievalInput,
) -> SpokeResult<RetrievalResponse> {
    let rows = match sqlx::query(CANDIDATES)
        .bind(collection)
        .fetch_all(pool)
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

    let query_vec = input
        .query_vec
        .as_deref()
        .filter(|vector| !vector.is_empty());
    let mut candidates = Vec::with_capacity(rows.len());
    let mut per_document: BTreeMap<String, usize> = BTreeMap::new();
    let mut truncated = 0usize;
    for row in &rows {
        let kind: String = row.get("kind");
        // The frame loads reserved kinds whole; they are never a candidate and never a statistic.
        if HARD_RULE_KINDS.contains(&kind.as_str()) {
            continue;
        }
        let entry_id: String = row.get("entry_id");
        let seen = per_document.entry(entry_id.clone()).or_insert(0);
        if *seen >= input.per_document_cap {
            truncated += 1;
            continue;
        }
        *seen += 1;

        let section_id: String = row.get("section_id");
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

        let similarity = match query_vec {
            Some(query_vec) => {
                let dimensions: Option<i64> = match row.try_get("dimensions") {
                    Ok(dimensions) => dimensions,
                    Err(error) => {
                        return storage("the vector dimensions could not be read", &error)
                    }
                };
                let embedding: Option<Vec<u8>> = match row.try_get("embedding") {
                    Ok(embedding) => embedding,
                    Err(error) => return storage("the vector embedding could not be read", &error),
                };
                match (dimensions, embedding) {
                    // A vector under another dimension is never compared or mixed: it is simply
                    // not part of this query's vector channel.
                    (Some(dimensions), Some(embedding))
                        if usize::try_from(dimensions).ok() == Some(query_vec.len()) =>
                    {
                        let stored = match decode_vector(&embedding, query_vec.len()) {
                            SpokeResult::Ok(vector) => vector,
                            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                        };
                        Some(cosine(query_vec, &stored))
                    }
                    _ => None,
                }
            }
            None => None,
        };

        candidates.push(Candidate {
            collection: row.get("collection"),
            entry_id,
            section_id,
            position: row.get("byte_start"),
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
        .map(|index| RetrievalCandidate {
            collection: candidates[index].collection.clone(),
            entry_id: candidates[index].entry_id.clone(),
            section_id: candidates[index].section_id.clone(),
            score: fused[index],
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

/// BM25 over the candidate set only: `N`, the document frequencies and the average length all
/// come from `candidates`, so no hidden row moves a visible score.
fn lexical_scores(candidates: &mut [Candidate], terms: &[String]) {
    let count = candidates.len() as f64;
    if count == 0.0 {
        return;
    }
    let total: usize = candidates.iter().map(|candidate| candidate.length).sum();
    let average = total as f64 / count;
    if average == 0.0 {
        return;
    }
    for term in terms {
        let matching = candidates
            .iter()
            .filter(|candidate| candidate.terms.contains_key(term))
            .count() as f64;
        let idf = (1.0 + (count - matching + 0.5) / (matching + 0.5)).ln();
        for candidate in candidates.iter_mut() {
            let frequency = candidate.terms.get(term).copied().unwrap_or(0) as f64;
            if frequency == 0.0 {
                continue;
            }
            let length = candidate.length as f64;
            let denominator = frequency + BM25_K1 * (1.0 - BM25_B + BM25_B * length / average);
            candidate.lexical += idf * frequency * (BM25_K1 + 1.0) / denominator;
        }
    }
}

/// The deterministic tie-break: document identity, then section position, then section id.
fn section_order(left: &Candidate, right: &Candidate) -> Ordering {
    left.entry_id
        .cmp(&right.entry_id)
        .then_with(|| left.position.cmp(&right.position))
        .then_with(|| left.section_id.cmp(&right.section_id))
}

/// The query's terms, in first-seen order and lowercased — the token rule the projection applies.
fn query_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for term in query.split(|character: char| !character.is_alphanumeric()) {
        if term.is_empty() {
            continue;
        }
        let term = term.to_lowercase();
        if !terms.contains(&term) {
            terms.push(term);
        }
    }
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
