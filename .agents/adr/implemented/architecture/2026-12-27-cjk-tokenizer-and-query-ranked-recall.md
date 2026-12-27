# ADR: Shared deterministic CJK and ASCII tokenizer, projection compiler bump, and query-ranked recall

Status: implemented — shared zero-dependency tokenization, compiler version bump, and query-ranked `recall_context` Knowledge packing ship across `mindcore-base`, `mindcore-spi`, `mindcore-sqlite`, and `mindcore-runtime`
Date: 2026-12-27
Related: `2026-11-27-canonical-knowledge-format.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-12-25-concurrent-sqlite-route-a-lite.md`, `2026-11-27-layered-knowledge-retrieval.md`

## Problem

Separate lexical helpers in the SPI, SQLite, and runtime crates split text on ASCII word boundaries only. Chinese and mixed CJK and ASCII queries produced whole-sentence tokens or empty matches, so relevant Knowledge entries and sections failed to rank. The projection index also stored tokens produced by the old tokenizer, which meant changing tokenization without bumping the projection compiler version would silently mix incompatible index rows.

On the `recall_context` read path, Knowledge entries were packed in stored `entry_id` order instead of matching the caller's query. Under a tight token budget, earlier unrelated entries could consume the Knowledge share before matching entries were visited.

## Decision

Mindcore shares one zero-dependency deterministic tokenizer in `mindcore-base`, bumps the canonical knowledge compiler version to invalidate old projection rows, and ranks `recall_context` Knowledge deterministically when a query is supplied.

- **Shared CJK and ASCII tokenizer.** `crates/mindcore-base/src/tokenize.rs` exposes `is_cjk_ideograph`, `is_single_cjk_term`, `tokenize`, `query_terms`, and `MAX_QUERY_TERMS` (`128`). Non-CJK alphanumeric runs split on non-alphanumeric or CJK boundaries and lowercase. CJK ideograph runs emit overlapping two-character bigrams in order, with a single-character unigram fallback when a run has length one. It uses no hash container (`BTreeSet` only for deduplication), so token order is identical across processes and platforms. `mindcore-spi`, `mindcore-sqlite`, and `mindcore-runtime` all call this module instead of duplicating tokenizers.
- **Projection compiler version bump.** As required by `2026-11-27-canonical-knowledge-format.md` whenever derived output changes, `compiler::VERSION` in `crates/mindcore-runtime/src/knowledge/compiler.rs` advances from `canonical-knowledge/2` to `canonical-knowledge/3`. Existing projection rows keyed on the prior version are rebuilt on demand instead of mixing old and new tokens. The live value is owned by `compiler::VERSION`.
- **Query-ranked `recall_context` Knowledge packing.** `KnowledgeReleaseQuery` gains `query: Option<&str>`. When a query yields tokens and no keyset cursor (`after_entry_id`) is active, `knowledge_release` collects candidates into `BoundedRankedSet` within the byte budget and packs them in `(score DESC, entry_id ASC)` order. The snapshot digest continues to fold in strict `entry_id ASC` order so pin verification remains deterministic and unaffected by ranking order.
- **Bidirectional water-filling budget.** `KnowledgeReadPlan.knowledge_reserve` lets callers override the default 50/50 split between Memory and Knowledge when both stores hold content (`2026-12-25-concurrent-sqlite-route-a-lite.md`). Unused bytes from either side flow to the other without issuing extra storage reads.

## Alternatives considered

- **Add a heavyweight CJK segmentation dictionary or ICU dependency.** Rejected. Dictionaries add large static data, platform-dependent build costs, and version drift. Overlapping CJK bigrams with unigram fallback stay zero-dependency, deterministic, and fast.
- **Keep separate tokenizers per crate.** Rejected. Drift between query tokenization and projection indexing causes silent recall misses. One module in `mindcore-base` guarantees identical tokens on both sides.
- **Change tokenization without bumping `compiler::VERSION`.** Rejected. Derived projection indexes key cache validity on `(blob, compiler version)`. Reusing old projection rows under new query tokenization would miss matches silently.
- **Fold the snapshot digest in ranked order.** Rejected. Ranking order changes with the query; folding the digest in strict `entry_id ASC` order keeps pin checks consistent with the underlying admitted snapshot.

## Consequences

- English, Chinese, and mixed queries share one deterministic tokenization rule across indexing, retrieval, policy checks, and `recall_context`.
- The compiler version bump triggers a one-time per-document projection rebuild for stores populated under the previous compiler version, never mixing old and new token rows.
- `BoundedRankedSet` caps retained candidate memory to the requested byte budget while surfacing higher-scoring Knowledge entries ahead of unrelated entries with earlier ids.
- Callers that rely on stored `entry_id` order pass no query or paginate with `after_entry_id`; query-ranked packing applies only when a non-empty query is present without a cursor.
- `MAX_QUERY_TERMS` bounds scoring work per query so oversized inputs cannot multiply scan cost across every candidate row.

## Implementation evidence

- `crates/mindcore-base/src/tokenize.rs` (`MAX_QUERY_TERMS`, `is_cjk_ideograph`, `is_single_cjk_term`, `tokenize`, `query_terms`)
- `crates/mindcore-runtime/src/knowledge/compiler.rs` (`VERSION`)
- `crates/mindcore-runtime/src/spoke/entry/catchup.rs`, `crates/mindcore-runtime/src/spoke/policy.rs`, `crates/mindcore-runtime/src/spoke/served_knowledge.rs`
- `crates/mindcore-sqlite/src/knowledge.rs` (`KnowledgeReleaseQuery`, `BoundedRankedSet`, `knowledge_release`)
- `crates/mindcore-sqlite/src/retrieval.rs` (`query_terms`)
- `crates/mindcore-spi/src/workflows.rs` (`KnowledgeReadPlan`, `knowledge_reserve`, `query_terms`)
- `crates/mindcore-spi/tests/workflows.rs` (`recall_context_explicit_knowledge_reserve_and_edge_clamping`)
- `crates/mindcore-cli/tests/cli_and_mcp.rs` (`recall_context_8192_mixed_and_knowledge_reserve`)
- `crates/mindcore-nshm/tests/paged_reads.rs` (`recall_context_50_50_default_and_explicit_knowledge_reserve`)
