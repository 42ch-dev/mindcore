//! The retrieval channel over the projected section rows: the admitted visible set, the
//! per-document cap, the two channels and their reciprocal-rank fusion (HKX 62–70).
//!
//! Every case seeds the projection rows directly — the projection's own statements are tested
//! beside this file — so the assertions are about ranking, never about projection.

use tempfile::TempDir;

use mindcore_spi::retrieval::{
    ChannelReadiness, RetrievalChannel, RetrievalInput, RetrievalResponse, VectorQuery, VisibleSet,
};
use mindcore_spi::EmbeddingIdentity;
use mindcore_sqlite::projection::{
    read_cursor, read_document, replace_document, DocumentIndexRow, DocumentRow, ProjectionRows,
    SectionIndexRow, SectionRow, VectorRow,
};
use mindcore_sqlite::retrieval::SqliteRetrieval;
use mindcore_sqlite::vectors::encode_vector;
use mindcore_sqlite::{ConnectionHandle, MindStore};
use spoke_operations::{SpokeRejectCode, SpokeResult};

const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMPILER: &str = "canonical-knowledge/2";
const DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
/// The child probe re-runs this exact query, so both processes rank the same input.
const PROBE_QUERY: &str = "alpha";
const PROBE_K: usize = 4;
const PROBE_ENV: &str = "MINDCORE_RETRIEVAL_PROBE_DB";
const PROBE_SECTIONS: &[&str] = &["s1", "s2"];
/// The seeded probe corpus: three documents of `mind_a`, two sections each.
const PROBE_DOCUMENTS: &[&str] = &["spec.a", "spec.b", "spec.c"];

struct Seed<'a> {
    section_id: &'a str,
    kind: &'a str,
    text: &'a str,
    tokens: &'a str,
    /// The components and the embedding model they were produced under, when the section has a
    /// vector row.
    vector: Option<(Vec<f32>, &'a str)>,
}

fn projection(collection: &str, entry_id: &str, seeds: &[Seed<'_>]) -> ProjectionRows {
    let mut offset = 0u64;
    let mut sections = Vec::with_capacity(seeds.len());
    let mut section_index = Vec::with_capacity(seeds.len());
    let mut vectors = Vec::new();
    for seed in seeds {
        let byte_start = offset;
        let byte_end = byte_start + seed.text.len() as u64;
        offset = byte_end;
        sections.push(SectionRow {
            section_id: seed.section_id.to_string(),
            kind: seed.kind.to_string(),
            byte_start,
            byte_end,
            title: seed.section_id.to_string(),
            span_digest: DIGEST.to_string(),
            fingerprint: DIGEST.to_string(),
        });
        section_index.push(SectionIndexRow {
            section_id: seed.section_id.to_string(),
            text: seed.text.to_string(),
            tokens: seed.tokens.to_string(),
        });
        if let Some((vector, model)) = &seed.vector {
            vectors.push(VectorRow {
                section_id: seed.section_id.to_string(),
                section_fingerprint: DIGEST.to_string(),
                provider: "p".to_string(),
                model: model.to_string(),
                model_version: "1".to_string(),
                dimensions: vector.len() as u64,
                embedding: expect_ok(encode_vector(vector), "an encoded fixture vector"),
            });
        }
    }
    ProjectionRows {
        document: DocumentRow {
            collection: collection.to_string(),
            entry_id: entry_id.to_string(),
            path: format!("docs/{entry_id}.md"),
            version: 1,
            commit: COMMIT.to_string(),
            compiler: COMPILER.to_string(),
            span_digest: DIGEST.to_string(),
        },
        sections,
        document_index: Some(DocumentIndexRow {
            title: entry_id.to_string(),
            summary: String::new(),
            tokens: r#"{}"#.to_string(),
            kind: None,
            tags: Vec::new(),
            byte_size: 0,
        }),
        section_index,
        vectors,
    }
}

fn note<'a>(section_id: &'a str, tokens: &'a str) -> Seed<'a> {
    Seed {
        section_id,
        kind: "note",
        text: "fixture body",
        tokens,
        vector: None,
    }
}

fn vector_note<'a>(
    section_id: &'a str,
    tokens: &'a str,
    vector: Vec<f32>,
    model: &'a str,
) -> Seed<'a> {
    Seed {
        section_id,
        kind: "note",
        text: "fixture body",
        tokens,
        vector: Some((vector, model)),
    }
}

/// The admitted set a test names explicitly: `(entry_id, section ids)`.
fn visible(entries: &[(&str, &[&str])]) -> VisibleSet {
    let mut set = VisibleSet::new();
    for (entry_id, sections) in entries {
        for section in *sections {
            set.admit(*entry_id, *section);
        }
    }
    set
}

fn identity(model: &str) -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: "p".to_string(),
        model_id: model.to_string(),
        model_version: "1".to_string(),
        dim: 2,
    }
}

fn input(text: &str, k: usize, cap: usize, visible: VisibleSet) -> RetrievalInput {
    RetrievalInput {
        text: text.to_string(),
        query: None,
        k,
        per_document_cap: cap,
        visible,
    }
}

fn vector_input(
    text: &str,
    k: usize,
    cap: usize,
    visible: VisibleSet,
    vector: Vec<f32>,
    model: &str,
) -> RetrievalInput {
    RetrievalInput {
        text: text.to_string(),
        query: Some(VectorQuery {
            vector,
            identity: identity(model),
        }),
        k,
        per_document_cap: cap,
        visible,
    }
}

fn probe_visible() -> VisibleSet {
    let entries: Vec<(&str, &[&str])> = PROBE_DOCUMENTS
        .iter()
        .map(|entry_id| (*entry_id, PROBE_SECTIONS))
        .collect();
    visible(&entries)
}

async fn store(temp: &TempDir, name: &str) -> MindStore {
    MindStore::open(&temp.path().join(name))
        .await
        .expect("a migrated store")
}

async fn seed(connection: &ConnectionHandle, rows: &ProjectionRows) {
    match replace_document(connection, None, rows).await {
        SpokeResult::Ok(true) => {}
        SpokeResult::Ok(false) => panic!("the fixture write was fenced"),
        SpokeResult::Reject(reject) => panic!("the fixture rows were refused: {reject:?}"),
    }
}

async fn search(
    channel: &SqliteRetrieval,
    collection: &str,
    input: &RetrievalInput,
) -> RetrievalResponse {
    match channel.search(collection, input).await {
        SpokeResult::Ok(response) => response,
        SpokeResult::Reject(reject) => panic!("the query was refused: {reject:?}"),
    }
}

/// One ranking under an explicit admitted pin set.
async fn search_admitted(
    channel: &SqliteRetrieval,
    collection: &str,
    input: &RetrievalInput,
    pinned: &[(&str, u64)],
) -> RetrievalResponse {
    match channel.search_admitted(collection, input, pinned).await {
        SpokeResult::Ok(response) => response,
        SpokeResult::Reject(reject) => panic!("the pinned query was refused: {reject:?}"),
    }
}

fn scores(response: &RetrievalResponse) -> Vec<f64> {
    response
        .candidates
        .iter()
        .map(|candidate| candidate.score)
        .collect()
}

fn order(response: &RetrievalResponse) -> Vec<String> {
    response
        .candidates
        .iter()
        .map(|candidate| {
            format!(
                "{}/{}/{}",
                candidate.collection, candidate.entry_id, candidate.section_id
            )
        })
        .collect()
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

/// A corpus where one collection matches strongly and the queried one matches weakly: `k` must
/// still come back from inside the requested collection (HKX:62).
#[tokio::test]
async fn the_lexical_channel_returns_k_rows_inside_the_requested_collection() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "in_collection").await.connection();
    for entry in ["spec.a", "spec.b"] {
        seed(
            &connection,
            &projection(
                "mind_a",
                entry,
                &[
                    note("s1", r#"{"alpha":[0]}"#),
                    note("s2", r#"{"alpha":[1]}"#),
                ],
            ),
        )
        .await;
    }
    for entry in ["spec.c", "spec.d", "spec.e"] {
        seed(
            &connection,
            &projection(
                "mind_b",
                entry,
                &[
                    note("s1", r#"{"alpha":[0,1,2,3,4]}"#),
                    note("s2", r#"{"alpha":[5,6,7,8,9]}"#),
                ],
            ),
        )
        .await;
    }

    let channel = SqliteRetrieval::new(connection.clone());
    let in_a = visible(&[("spec.a", PROBE_SECTIONS), ("spec.b", PROBE_SECTIONS)]);
    let response = search(&channel, "mind_a", &input(PROBE_QUERY, 3, 8, in_a)).await;
    assert_eq!(response.candidates.len(), 3);
    assert!(
        response
            .candidates
            .iter()
            .all(|candidate| candidate.collection == "mind_a"),
        "a query returns nothing outside its collection: {:?}",
        order(&response)
    );

    let in_b = visible(&[
        ("spec.c", PROBE_SECTIONS),
        ("spec.d", PROBE_SECTIONS),
        ("spec.e", PROBE_SECTIONS),
    ]);
    let other = search(&channel, "mind_b", &input(PROBE_QUERY, 3, 8, in_b)).await;
    assert_eq!(other.candidates.len(), 3);
    assert!(other
        .candidates
        .iter()
        .all(|candidate| candidate.collection == "mind_b"));
}

/// Only the caller's admitted sections rank: a hidden same-collection section is neither returned
/// nor counted, takes no cap slot and moves no statistic (HKX:27,63–65).
#[tokio::test]
async fn only_admitted_sections_rank_and_a_hidden_one_moves_no_score_or_cap_slot() {
    let temp = TempDir::new().expect("temporary root");
    let partial = store(&temp, "partial").await.connection();
    let admitted_only = store(&temp, "admitted_only").await.connection();
    // `s1` and `s3` are hidden and strongly matching; only `s2` and `s4` are admitted.
    seed(
        &partial,
        &projection(
            "mind_a",
            "spec.a",
            &[
                note("s1", r#"{"alpha":[0,1,2,3,4,5,6,7,8,9]}"#),
                note("s2", r#"{"alpha":[0]}"#),
                note("s3", r#"{"alpha":[0,1,2,3,4,5]}"#),
                note("s4", r#"{"alpha":[0,1]}"#),
            ],
        ),
    )
    .await;
    seed(
        &admitted_only,
        &projection(
            "mind_a",
            "spec.a",
            &[
                note("s2", r#"{"alpha":[0]}"#),
                note("s4", r#"{"alpha":[0,1]}"#),
            ],
        ),
    )
    .await;
    let admitted = visible(&[("spec.a", &["s2", "s4"])]);

    // Cap 1: only the first *admitted* section may occupy the slot.
    let response = search(
        &SqliteRetrieval::new(partial),
        "mind_a",
        &input(PROBE_QUERY, 10, 1, admitted.clone()),
    )
    .await;
    let reference = search(
        &SqliteRetrieval::new(admitted_only),
        "mind_a",
        &input(PROBE_QUERY, 10, 1, admitted),
    )
    .await;
    let ranked_key = |c: &mindcore_spi::retrieval::RetrievalCandidate| {
        (
            c.collection.clone(),
            c.entry_id.clone(),
            c.section_id.clone(),
            c.score.to_bits(),
            c.source_id.clone(),
            c.version,
        )
    };
    assert_eq!(
        response
            .candidates
            .iter()
            .map(ranked_key)
            .collect::<Vec<_>>(),
        reference
            .candidates
            .iter()
            .map(ranked_key)
            .collect::<Vec<_>>(),
        "a hidden section moves no score and takes no cap slot"
    );
    assert_eq!(
        response.candidates[0].source_id.as_deref(),
        Some("docs/spec.a.md")
    );
    assert_eq!(response.candidates[0].version, Some(1));
    assert!(response.candidates[0]
        .quote_span
        .as_ref()
        .is_some_and(|span| span["byte_start"].is_u64()
            && span["byte_end"].is_u64()
            && span["span_digest"].is_string()));
    assert_eq!(response.readiness.truncated, reference.readiness.truncated);
    assert_eq!(order(&response), ["mind_a/spec.a/s2"]);
}

/// A hard-rule section is never a candidate and never a statistic: the same corpus with and
/// without it gives the same candidates, scores and readiness (HKX:66, HCR:84).
#[tokio::test]
async fn a_reserved_rule_section_never_enters_the_ranked_set_or_its_statistics() {
    let temp = TempDir::new().expect("temporary root");
    let without = store(&temp, "without_rule").await.connection();
    let with = store(&temp, "with_rule").await.connection();
    let corpus = [
        note("s1", r#"{"alpha":[0]}"#),
        note("s2", r#"{"alpha":[1,2]}"#),
    ];
    seed(&without, &projection("mind_a", "spec.a", &corpus)).await;
    let mut ruled = vec![Seed {
        section_id: "s0",
        kind: "rule",
        text: "a rule that quotes alpha",
        tokens: r#"{"alpha":[0,1,2,3,4,5,6,7,8]}"#,
        vector: None,
    }];
    ruled.extend(corpus.iter().map(|seed| Seed {
        section_id: seed.section_id,
        kind: seed.kind,
        text: seed.text,
        tokens: seed.tokens,
        vector: None,
    }));
    seed(&with, &projection("mind_a", "spec.a", &ruled)).await;

    let all = visible(&[("spec.a", &["s0", "s1", "s2"])]);
    let plain = search(
        &SqliteRetrieval::new(without),
        "mind_a",
        &input(PROBE_QUERY, 10, 8, all.clone()),
    )
    .await;
    let ranked = search(
        &SqliteRetrieval::new(with),
        "mind_a",
        &input(PROBE_QUERY, 10, 8, all),
    )
    .await;
    let ranked_key = |c: &mindcore_spi::retrieval::RetrievalCandidate| {
        (
            c.collection.clone(),
            c.entry_id.clone(),
            c.section_id.clone(),
            c.score.to_bits(),
            c.source_id.clone(),
            c.version,
        )
    };
    assert_eq!(
        plain.candidates.iter().map(ranked_key).collect::<Vec<_>>(),
        ranked.candidates.iter().map(ranked_key).collect::<Vec<_>>(),
    );
    assert_eq!(plain.readiness, ranked.readiness);
    assert!(ranked
        .candidates
        .iter()
        .all(|candidate| candidate.section_id != "s0"));
}

/// A document whose cursor no longer names its row is not a candidate, and its presence changes
/// nothing: the read discipline re-indexes it before ranking, so the channel never sees it
/// (HKX:63–65).
#[tokio::test]
async fn a_document_the_read_path_would_reindex_is_never_ranked() {
    let temp = TempDir::new().expect("temporary root");
    let plain = store(&temp, "plain").await.connection();
    let stale = store(&temp, "stale").await.connection();
    for entry in ["spec.a", "spec.b"] {
        let rows = projection(
            "mind_a",
            entry,
            &[
                note("s1", r#"{"alpha":[0]}"#),
                note("s2", r#"{"beta":[1]}"#),
            ],
        );
        seed(&plain, &rows).await;
        seed(&stale, &rows).await;
    }
    // A hidden row the query would rank first if it were visible.
    let hidden = projection(
        "mind_a",
        "spec.hidden",
        &[note("s1", r#"{"alpha":[0,1,2,3,4,5,6,7,8,9]}"#)],
    );
    seed(&stale, &hidden).await;
    sqlx::query(
        "UPDATE projection_cursors SET projected_version = 2 WHERE entry_id = 'spec.hidden'",
    )
    .execute(&mut *stale.acquire().await.expect("the store's connection"))
    .await
    .expect("move the hidden document's cursor off its row");

    // The read path's own decision input: the cursor names a version the row does not carry.
    let cursor = expect_ok(
        read_cursor(&stale, "mind_a", "spec.hidden").await,
        "the hidden cursor",
    )
    .expect("the hidden cursor exists");
    let document = expect_ok(
        read_document(&stale, "mind_a", "spec.hidden").await,
        "the hidden document",
    )
    .expect("the hidden document exists");
    assert_ne!(cursor.version, document.document.version);

    // `spec.hidden` is admitted, so only the projection predicate can exclude it.
    let admitted = visible(&[
        ("spec.a", PROBE_SECTIONS),
        ("spec.b", PROBE_SECTIONS),
        ("spec.hidden", &["s1"]),
    ]);
    let visible_response = search(
        &SqliteRetrieval::new(plain),
        "mind_a",
        &input(PROBE_QUERY, 10, 8, admitted.clone()),
    )
    .await;
    let hidden_present = search(
        &SqliteRetrieval::new(stale),
        "mind_a",
        &input(PROBE_QUERY, 10, 8, admitted),
    )
    .await;
    assert_eq!(visible_response, hidden_present);
}

/// The cap truncates the candidate list before scoring — the kept set's scores equal a corpus
/// that only carried those sections — and reports what it removed instead of refusing (D22).
#[tokio::test]
async fn the_per_document_cap_truncates_before_scoring_and_reports_the_count() {
    let temp = TempDir::new().expect("temporary root");
    let capped = store(&temp, "capped").await.connection();
    let kept = store(&temp, "kept").await.connection();
    let sections: Vec<Seed<'_>> = vec![
        note("s1", r#"{"alpha":[0]}"#),
        note("s2", r#"{"alpha":[0,1]}"#),
        note("s3", r#"{"alpha":[0,1,2]}"#),
        note("s4", r#"{"alpha":[0,1,2,3]}"#),
        note("s5", r#"{"alpha":[0,1,2,3,4]}"#),
    ];
    seed(&capped, &projection("mind_a", "spec.long", &sections)).await;
    seed(&kept, &projection("mind_a", "spec.long", &sections[..2])).await;
    let all = visible(&[("spec.long", &["s1", "s2", "s3", "s4", "s5"])]);
    let pair = visible(&[("spec.long", &["s1", "s2"])]);

    let response = search(
        &SqliteRetrieval::new(capped),
        "mind_a",
        &input(PROBE_QUERY, 10, 2, all),
    )
    .await;
    let truncated_only = search(
        &SqliteRetrieval::new(kept),
        "mind_a",
        &input(PROBE_QUERY, 10, 2, pair),
    )
    .await;
    assert_eq!(response.readiness.truncated, 3);
    assert_eq!(response.candidates, truncated_only.candidates);
    assert_eq!(response.candidates.len(), 2);
    assert_eq!(truncated_only.readiness.truncated, 0);
}

/// No query vector means no vector channel: the lexical ranking is served alone and the readiness
/// flag says so (HKX:68). Nothing on this path holds a provider.
#[tokio::test]
async fn without_a_query_vector_the_vector_channel_is_unavailable() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "lexical").await.connection();
    seed(
        &connection,
        &projection("mind_a", "spec.a", &[note("s1", r#"{"alpha":[0]}"#)]),
    )
    .await;
    let admitted = visible(&[("spec.a", &["s1"])]);

    let response = search(
        &SqliteRetrieval::new(connection.clone()),
        "mind_a",
        &input(PROBE_QUERY, 5, 8, admitted.clone()),
    )
    .await;
    assert_eq!(response.readiness.lexical, ChannelReadiness::Served);
    assert_eq!(response.readiness.vector, ChannelReadiness::Unavailable);
    assert_eq!(response.candidates.len(), 1);

    // The same holds when the caller supplies a vector but the projection stores none: the
    // production projection writes an empty vector set, and the query must still be served.
    let response = search(
        &SqliteRetrieval::new(connection),
        "mind_a",
        &vector_input(PROBE_QUERY, 5, 8, admitted, vec![1.0, 0.0], "m"),
    )
    .await;
    assert_eq!(response.readiness.vector, ChannelReadiness::Unavailable);
    assert_eq!(response.candidates.len(), 1);
}

/// Both channels rank the admitted set and the fusion reorders them: B's vector first place lifts
/// it over A's lexical first place, with C second on both.
#[tokio::test]
async fn the_two_channels_fuse_by_reciprocal_rank_with_a_stable_tie_break() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "fused").await.connection();
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.a",
            &[vector_note(
                "s1",
                r#"{"alpha":[0,1,2]}"#,
                vec![0.3, 0.953939],
                "m",
            )],
        ),
    )
    .await;
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.b",
            &[vector_note("s1", r#"{"alpha":[0,1]}"#, vec![1.0, 0.0], "m")],
        ),
    )
    .await;
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.c",
            &[vector_note("s1", r#"{"alpha":[0]}"#, vec![0.6, 0.8], "m")],
        ),
    )
    .await;

    let admitted = visible(&[
        ("spec.a", &["s1"]),
        ("spec.b", &["s1"]),
        ("spec.c", &["s1"]),
    ]);
    let response = search(
        &SqliteRetrieval::new(connection),
        "mind_a",
        &vector_input(PROBE_QUERY, 10, 8, admitted, vec![1.0, 0.0], "m"),
    )
    .await;
    assert_eq!(response.readiness.vector, ChannelReadiness::Served);
    assert_eq!(
        order(&response),
        ["mind_a/spec.b/s1", "mind_a/spec.a/s1", "mind_a/spec.c/s1"]
    );
    // B: lexical 2, vector 1. A: lexical 1, vector 3. C: lexical 3, vector 2.
    let expected = [
        ("spec.b", 2usize, 1usize),
        ("spec.a", 1, 3),
        ("spec.c", 3, 2),
    ];
    for (candidate, (entry_id, lexical, vector)) in response.candidates.iter().zip(expected) {
        assert_eq!(candidate.entry_id, entry_id);
        let mut fused = 1.0 / (60.0 + lexical as f64);
        fused += 1.0 / (60.0 + vector as f64);
        assert_eq!(candidate.score, fused);
    }
}

/// Stored vectors are compared only under the query's pinned identity: same-dimension rows from
/// another model are never mixed into the vector channel (HKX:24,33,36).
#[tokio::test]
async fn a_vector_under_another_identity_is_never_compared_or_fused() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "identity").await.connection();
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.a",
            &[vector_note("s1", r#"{"beta":[0]}"#, vec![1.0, 0.0], "m1")],
        ),
    )
    .await;
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.b",
            &[vector_note("s1", r#"{"beta":[0]}"#, vec![0.0, 1.0], "m2")],
        ),
    )
    .await;

    let admitted = visible(&[("spec.a", &["s1"]), ("spec.b", &["s1"])]);
    let response = search(
        &SqliteRetrieval::new(connection),
        "mind_a",
        &vector_input(PROBE_QUERY, 10, 8, admitted, vec![1.0, 0.0], "m1"),
    )
    .await;
    assert_eq!(response.readiness.vector, ChannelReadiness::Served);
    assert_eq!(
        order(&response),
        ["mind_a/spec.a/s1"],
        "the other model's same-dimension row is not fused"
    );
}

/// A vector under another dimension is never compared or mixed; with no comparable row the
/// channel is unavailable rather than guessing.
#[tokio::test]
async fn a_vector_under_another_dimension_is_not_compared() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "dimension").await.connection();
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.a",
            &[vector_note(
                "s1",
                r#"{"alpha":[0]}"#,
                vec![1.0, 0.0, 0.0],
                "m",
            )],
        ),
    )
    .await;
    let admitted = visible(&[("spec.a", &["s1"])]);

    let response = search(
        &SqliteRetrieval::new(connection),
        "mind_a",
        &vector_input(PROBE_QUERY, 5, 8, admitted, vec![1.0, 0.0], "m"),
    )
    .await;
    assert_eq!(response.readiness.vector, ChannelReadiness::Unavailable);
    assert_eq!(
        response.candidates.len(),
        1,
        "the lexical channel still ranks"
    );
}

/// BM25 statistics come from the admitted candidates alone. The fixture is order-sensitive: with
/// the visible `(term frequency, length)` pairs `(2, 10)` and `(1, 2)`, `spec.b` outranks `spec.a`,
/// while a 100-token section entering the corpus statistics reverses them, so today's order only
/// holds while a hidden row stays out of the statistics (HKX:65).
#[tokio::test]
async fn a_hidden_section_cannot_enter_the_lexical_statistics() {
    let temp = TempDir::new().expect("temporary root");
    let plain = store(&temp, "statistics_plain").await.connection();
    let hidden = store(&temp, "statistics_hidden").await.connection();
    for connection in [&plain, &hidden] {
        seed(
            connection,
            &projection(
                "mind_a",
                "spec.a",
                &[note("s1", r#"{"alpha":[0,1],"pad":[0,1,2,3,4,5,6,7]}"#)],
            ),
        )
        .await;
        seed(
            connection,
            &projection(
                "mind_a",
                "spec.b",
                &[note("s1", r#"{"alpha":[0],"pad":[0]}"#)],
            ),
        )
        .await;
    }
    let pad: Vec<String> = (0..99).map(|position| position.to_string()).collect();
    let hundred = format!(r#"{{"alpha":[0],"pad":[{}]}}"#, pad.join(","));
    seed(
        &hidden,
        &projection("mind_a", "spec.hidden", &[note("s1", &hundred)]),
    )
    .await;

    let admitted = visible(&[("spec.a", &["s1"]), ("spec.b", &["s1"])]);
    let reference = search(
        &SqliteRetrieval::new(plain),
        "mind_a",
        &input(PROBE_QUERY, 10, 8, admitted.clone()),
    )
    .await;
    let with_hidden = search(
        &SqliteRetrieval::new(hidden),
        "mind_a",
        &input(PROBE_QUERY, 10, 8, admitted),
    )
    .await;
    assert_eq!(
        order(&reference),
        ["mind_a/spec.b/s1", "mind_a/spec.a/s1"],
        "the fixture's visible order is decided by its own statistics"
    );
    assert_eq!(
        reference, with_hidden,
        "a hidden section moves no lexical statistic"
    );
}

/// A same-dimension query whose components are not a comparable vector is refused before any row
/// is read; a valid query with no comparable stored row stays `Unavailable` (HKX:36).
#[tokio::test]
async fn a_meaningless_query_vector_is_refused_while_an_unmatched_one_is_unavailable() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "query_vector").await.connection();
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.a",
            &[vector_note("s1", r#"{"alpha":[0]}"#, vec![1.0, 0.0], "m")],
        ),
    )
    .await;
    let admitted = visible(&[("spec.a", &["s1"])]);
    let channel = SqliteRetrieval::new(connection);

    for (vector, description) in [
        (vec![f32::NAN, 0.0], "a NaN"),
        (vec![f32::INFINITY, 0.0], "an infinite"),
        (vec![0.0, 0.0], "an all-zero"),
    ] {
        let input = vector_input(PROBE_QUERY, 5, 8, admitted.clone(), vector, "m");
        match channel.search("mind_a", &input).await {
            SpokeResult::Ok(response) => panic!("{description} query was served: {response:?}"),
            SpokeResult::Reject(reject) => assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "{description} query vector"
            ),
        }
    }

    // A valid query under an identity no stored row carries ranks lexically and reports the
    // vector channel unavailable; it is not an invalid input.
    let response = search(
        &channel,
        "mind_a",
        &vector_input(PROBE_QUERY, 5, 8, admitted, vec![1.0, 0.0], "other"),
    )
    .await;
    assert_eq!(response.readiness.vector, ChannelReadiness::Unavailable);
    assert_eq!(response.candidates.len(), 1);
}

/// Equal fused scores order by document identity, then section position, then section id — a
/// lexical rank 1 and a vector rank 1 weigh the same, so the tie-break decides (HKX:67).
#[tokio::test]
async fn equal_fused_scores_break_on_document_identity() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "ties").await.connection();
    // `spec.z` ranks first lexically and carries no vector; `spec.a` carries the query's exact
    // vector and matches no term. Both fuse one rank-1 contribution.
    seed(
        &connection,
        &projection("mind_a", "spec.z", &[note("s1", r#"{"alpha":[0]}"#)]),
    )
    .await;
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.a",
            &[vector_note("s1", r#"{"beta":[0]}"#, vec![1.0, 0.0], "m")],
        ),
    )
    .await;

    let admitted = visible(&[("spec.a", &["s1"]), ("spec.z", &["s1"])]);
    let response = search(
        &SqliteRetrieval::new(connection),
        "mind_a",
        &vector_input(PROBE_QUERY, 10, 8, admitted, vec![1.0, 0.0], "m"),
    )
    .await;
    assert_eq!(
        order(&response),
        ["mind_a/spec.a/s1", "mind_a/spec.z/s1"],
        "the equal fused scores order on document identity"
    );
    assert_eq!(response.candidates[0].score, response.candidates[1].score);
    assert_eq!(response.candidates[0].score, 1.0 / 61.0);
}

/// The same query over the same file returns the same order in a second process (HKX:67).
#[tokio::test]
async fn the_same_query_returns_the_same_order_in_two_processes() {
    let temp = TempDir::new().expect("temporary root");
    let path = temp.path().join("probe.db");
    let store = MindStore::open(&path).await.expect("a migrated store");
    let connection = store.connection();
    for entry in PROBE_DOCUMENTS {
        seed(
            &connection,
            &projection(
                "mind_a",
                entry,
                &[
                    note("s1", r#"{"alpha":[0]}"#),
                    note("s2", r#"{"alpha":[0,1]}"#),
                ],
            ),
        )
        .await;
    }
    let here = order(
        &search(
            &SqliteRetrieval::new(connection),
            "mind_a",
            &input(PROBE_QUERY, PROBE_K, 8, probe_visible()),
        )
        .await,
    );

    let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "--exact",
            "retrieval_child_probe",
            "--ignored",
            "--nocapture",
        ])
        .env(PROBE_ENV, &path)
        .output()
        .expect("the child probe runs");
    assert!(
        output.status.success(),
        "the child probe exited with {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let there = stdout
        .lines()
        .find_map(|line| line.strip_prefix("ORDER:"))
        .expect("the child probe printed its order")
        .to_string();
    assert_eq!(there, here.join(","));
}

/// The child half of [`the_same_query_returns_the_same_order_in_two_processes`]: read the seeded
/// file through its own connection and print the order for the parent to compare.
#[tokio::test]
#[ignore = "re-executed by the_same_query_returns_the_same_order_in_two_processes"]
async fn retrieval_child_probe() {
    let Ok(path) = std::env::var(PROBE_ENV) else {
        return;
    };
    // A second process over the same file: the parent still holds the writer lock, so the
    // read-only child probe opens in read-only mode and ranks its rows.
    let store = MindStore::open_read_only(std::path::Path::new(&path))
        .await
        .expect("the seeded tenant database");
    let response = search(
        &SqliteRetrieval::new(store.connection()),
        "mind_a",
        &input(PROBE_QUERY, PROBE_K, 8, probe_visible()),
    )
    .await;
    println!("ORDER:{}", order(&response).join(","));
}

/// QC3b: the candidate statement is bound to the admitted pins. A document outside the set is
/// never read, so its rows take no cap slot, move no lexical statistic and load no vector:
/// pinning one document answers exactly what a collection holding only that document answers.
#[tokio::test]
async fn the_candidate_statement_is_bounded_by_the_admitted_pins() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "pinned").await.connection();
    let channel = SqliteRetrieval::new(connection.clone());
    seed(
        &connection,
        &projection("mind_a", "spec.a", &[note("s1", r#"{"alpha":[0]}"#)]),
    )
    .await;
    let pinned = [("spec.a", 1u64)];
    let before = search_admitted(
        &channel,
        "mind_a",
        &input("alpha", 10, 10, visible(&[("spec.a", &["s1"])])),
        &pinned,
    )
    .await;
    assert_eq!(order(&before), vec!["mind_a/spec.a/s1"]);

    // A document the caller is not admitted to, matching the term more often and carrying a
    // vector row: with the statement bound to the pins it must be invisible to the ranking.
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.b",
            &[
                note("s1", r#"{"alpha":[0,1,2,3,4,5]}"#),
                note("s2", r#"{"alpha":[0,1,2]}"#),
            ],
        ),
    )
    .await;
    let after = search_admitted(
        &channel,
        "mind_a",
        &input("alpha", 10, 10, visible(&[("spec.a", &["s1"])])),
        &pinned,
    )
    .await;
    assert_eq!(
        order(&after),
        order(&before),
        "an unpinned document adds no row to the page"
    );
    assert_eq!(
        scores(&after),
        scores(&before),
        "and its tokens move no lexical statistic"
    );

    // The same rows are rankable when they are the pin, so the bound is the admitted set.
    let own = search_admitted(
        &channel,
        "mind_a",
        &input("alpha", 10, 10, visible(&[("spec.b", &["s1", "s2"])])),
        &[("spec.b", 1u64)],
    )
    .await;
    assert_eq!(
        order(&own),
        vec!["mind_a/spec.b/s1", "mind_a/spec.b/s2"],
        "the unpinned document ranks under its own pin"
    );
}

fn encoded_tokens(text: &str) -> String {
    let mut positions: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (position, term) in mindcore_base::tokenize::tokenize(text)
        .into_iter()
        .enumerate()
    {
        positions.entry(term).or_default().push(position);
    }
    serde_json::to_string(&positions).expect("token map serializes")
}

#[tokio::test]
async fn bm25_ranks_english_cjk_single_char_and_mixed_queries() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "cjk_bm25").await.connection();
    let channel = SqliteRetrieval::new(connection.clone());

    let doc_full_cjk = encoded_tokens("更新发布策略文档");
    let doc_partial_cjk = encoded_tokens("发布新版本");
    let doc_single_cjk = encoded_tokens("策");
    let doc_mixed_full = encoded_tokens("Route A-lite 支持并发写入");
    let doc_mixed_partial = encoded_tokens("Route A-lite 单线程");
    let doc_english = encoded_tokens("Release policy checklist");
    let doc_unrelated = encoded_tokens("完全无关的内容");

    for (entry_id, tokens) in [
        ("doc.full_cjk", &doc_full_cjk),
        ("doc.partial_cjk", &doc_partial_cjk),
        ("doc.single_cjk", &doc_single_cjk),
        ("doc.mixed_full", &doc_mixed_full),
        ("doc.mixed_partial", &doc_mixed_partial),
        ("doc.english", &doc_english),
        ("doc.unrelated", &doc_unrelated),
    ] {
        seed(
            &connection,
            &projection("mind_a", entry_id, &[note("s1", tokens)]),
        )
        .await;
    }

    let vis = visible(&[
        ("doc.full_cjk", &["s1"]),
        ("doc.partial_cjk", &["s1"]),
        ("doc.single_cjk", &["s1"]),
        ("doc.mixed_full", &["s1"]),
        ("doc.mixed_partial", &["s1"]),
        ("doc.english", &["s1"]),
        ("doc.unrelated", &["s1"]),
    ]);

    let eng = search(
        &channel,
        "mind_a",
        &input("release policy", 10, 10, vis.clone()),
    )
    .await;
    assert_eq!(order(&eng), vec!["mind_a/doc.english/s1"]);

    let zh = search(&channel, "mind_a", &input("发布策略", 10, 10, vis.clone())).await;
    assert_eq!(
        order(&zh),
        vec!["mind_a/doc.full_cjk/s1", "mind_a/doc.partial_cjk/s1"],
        "full bigram match outranks partial bigram match and excludes unrelated docs"
    );

    let single = search(&channel, "mind_a", &input("策", 10, 10, vis.clone())).await;
    let single_order = order(&single);
    assert!(
        single_order.contains(&"mind_a/doc.single_cjk/s1".to_string()),
        "single-char CJK query matches unigram doc: {single_order:?}"
    );
    assert!(
        single_order.contains(&"mind_a/doc.full_cjk/s1".to_string()),
        "single-char CJK query matches multi-char bigram doc: {single_order:?}"
    );
    assert!(
        !single_order.contains(&"mind_a/doc.unrelated/s1".to_string()),
        "single-char CJK query excludes unrelated doc: {single_order:?}"
    );
    assert!(
        !single_order.contains(&"mind_a/doc.partial_cjk/s1".to_string()),
        "single-char CJK query excludes doc without the character: {single_order:?}"
    );

    let mixed = search(
        &channel,
        "mind_a",
        &input("Route A-lite 并发写入", 10, 10, vis),
    )
    .await;
    assert_eq!(
        order(&mixed),
        vec!["mind_a/doc.mixed_full/s1", "mind_a/doc.mixed_partial/s1"],
        "mixed ASCII+CJK match outranks ASCII-only partial match"
    );
}

/// A stored section vector is comparable only while its `section_fingerprint` matches the
/// projected section's `fingerprint`: a row embedded for another body is never loaded or fused,
/// and the vector channel stays unavailable when it was the only row.
#[tokio::test]
async fn a_vector_for_a_stale_section_fingerprint_is_not_compared() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "fingerprint").await.connection();
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.a",
            &[vector_note("s1", r#"{"alpha":[0]}"#, vec![1.0, 0.0], "m")],
        ),
    )
    .await;
    sqlx::query("UPDATE vectors SET section_fingerprint = ?1")
        .bind("0".repeat(32))
        .execute(&mut *connection.acquire().await.expect("a lease"))
        .await
        .expect("stale the fixture vector fingerprint");
    let admitted = visible(&[("spec.a", &["s1"])]);
    let response = search(
        &SqliteRetrieval::new(connection),
        "mind_a",
        &vector_input(PROBE_QUERY, 5, 8, admitted, vec![1.0, 0.0], "m"),
    )
    .await;
    assert_eq!(response.readiness.vector, ChannelReadiness::Unavailable);
    assert_eq!(response.candidates.len(), 1);
}

/// A stored row is comparable only when its `identity_hash` is the query identity's canonical
/// hash; a row with the same provider/model/version/dim tuple but a different partition hash is
/// never loaded or fused, and the vector channel stays unavailable when it was the only row.
#[tokio::test]
async fn a_vector_with_another_identity_hash_is_not_compared() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "identity_hash").await.connection();
    seed(
        &connection,
        &projection(
            "mind_a",
            "spec.a",
            &[vector_note("s1", r#"{"alpha":[0]}"#, vec![1.0, 0.0], "m")],
        ),
    )
    .await;
    // Stamp a foreign partition hash onto the stored row while keeping the same 4-tuple and
    // bytes: only the canonical identity hash may unlock the vector channel.
    sqlx::query("UPDATE vectors SET identity_hash = ?1")
        .bind("0".repeat(64))
        .execute(&mut *connection.acquire().await.expect("a lease"))
        .await
        .expect("repartition the fixture vector");
    let admitted = visible(&[("spec.a", &["s1"])]);
    let response = search(
        &SqliteRetrieval::new(connection),
        "mind_a",
        &vector_input(PROBE_QUERY, 5, 8, admitted, vec![1.0, 0.0], "m"),
    )
    .await;
    assert_eq!(response.readiness.vector, ChannelReadiness::Unavailable);
    assert_eq!(response.candidates.len(), 1);
}
