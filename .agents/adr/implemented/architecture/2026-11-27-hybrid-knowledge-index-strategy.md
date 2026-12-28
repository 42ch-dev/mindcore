# ADR: Lexical and vector retrieval over one visible candidate set, fused by rank
Status: implemented — the delivered subset is the standing decision; unfinished acceptance remains in the same-name proposed record
Date: 2026-11-27
Related: `2026-11-27-derived-knowledge-indexes.md`, `2026-11-27-layered-knowledge-retrieval.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`

## Problem

A lexical index alone misses paraphrase: a question phrased differently from the document returns nothing, and the reader concludes the rule does not exist. A vector index alone misses exact tokens: identifiers, version strings, error codes and rare terms are exactly the queries where a nearest-neighbour search is least reliable, and the answer must be the section that literally names the symbol.

Mixing both carelessly creates a worse failure. If one index ranks globally and the Mind or subtree filter is applied afterwards, the top results are consumed by rows the caller may not see, and the filtered answer is short or empty even though the corpus is full. Mind and subtree filtering is not per-item disclosure: a row can belong to the right Mind and still be one the caller may not read, and filtering for that after `k` hides rows *and* leaks their effect through the count. If term statistics are computed across Minds, one Mind's corpus changes another Mind's ranking, which breaks isolation in a way no access check would catch. And if sections are ranked before documents, one long document can fill every candidate slot, so a document whose summary matches strongly never reaches the navigation layer.

Two product invariants raise the stakes. **Zero-lag retrieval-time revocation** requires that authentication, grant liveness and revocation checks run before any cache or index is consulted, so a revoked policy never re-enters context; a predicate evaluated after ranking cannot promise that. **Deterministic frame assembly** requires that the same input, snapshot and cursor set produce the same ranking with no model call on the fast path; fusion that depends on a reranker or on a per-deployment provider cannot promise that either.

Before this decision, S5 had delivered the per-tenant projection rows — `documents`, `sections`, `document_index`, `section_index`, `vectors` and the cursors (`migrations/0005_projection.sql`, `2026-11-27-derived-knowledge-indexes.md`) — as token/JSON and BLOB rows, but no ranked `search` or fusion existed. This decision selected the retrieval strategy without prematurely adding a heavy accelerator index.

## Decision

Lexical and vector retrieval share one visible candidate set and fuse their rankings with RRF. Visibility is the read path's predicate, hidden and retired rows affect neither candidates nor statistics, hard rules stay outside ranking, and repeated queries are deterministic. Vector writes verify the embedding identity and embedded-text digest. Search results carry `DocumentRef` (`document_ref {collection, entry_id}`) across primary and shared collections, and lexical plus vector section recall operate over the admitted set. A `RetrievalMod` may reorder only soft candidates.

The runtime facade exposes this hybrid read through `Mind::search(query, limit)` and `Mind::search_with_vector(query, vector, limit)`:

- `Mind::search` delegates admission to `layered_read`/`ensure` on the Mind's registered collection, then embeds the query via the host-bound `Embedder` (`MindProviders.embedder`, supplied through `with_providers`) when `identity()` returns a serving `EmbeddingIdentity`, embedding outside any SQLite transaction and fusing the vector channel under that identity with lexical ranking. Without an embedder, without an identity, or when `embed_batch` answers `EmbeddingsUnavailable`, it runs the same admitted search lexically without calling a model further or failing the read. The facade adds no separate ranking implementation.
- `Mind::search_with_vector` runs the same admitted layered search with a caller-supplied `mindcore_spi::VectorQuery` (`vector` plus `identity`) ranked alongside lexical, without calling the host embedder — supporting callers (such as Mind Viewer's `ContextPreview` through a private embedder bridge) that already hold a query vector and its identity. Every candidate and hit is still re-authorized on the served read path.
- The 30-case deterministic empirical truth probe (PR `#290`, `crates/mindcore-consumer-tests/tests/empirical_truth_probe.rs`) runs against the public `mindcore-runtime` API across six groups of five cases: English lexical recall, CJK lexical recall, mixed English plus CJK hybrid recall with an injected offline `Embedder`, paraphrase and cross-language recall, unified three-layer frame assembly under tight budgets derived from runtime-measured full-layer sizes, and zero recurrence after `knowledge_supersede`, `knowledge_revoke`, and `delete_record` tombstones. Retrieval cases compare lexical-only `Mind::search` against embedder-injected `Mind::search` on the same isolated temporary hosts, with target and distractor section vectors planted under one embedding identity via the system `sqlite3` CLI and deterministic store close between hosts.

Two-stage L0-to-section scoping, optional model-enhanced projection fallback, and the measured gate for partitioned vector indexes remain proposed in the same-name `proposed/` record.

### Implementation evidence

- `crates/mindcore-sqlite/src/retrieval.rs::search`
- `crates/mindcore-sqlite/tests/retrieval.rs`
- `crates/mindcore-runtime/src/mind.rs` (`Mind::search`, `Mind::search_with_vector`, and unit tests for embedder hybrid, missing-identity, `EmbeddingsUnavailable` lexical fallback, and explicit-vector paths)
- `crates/mindcore-runtime/tests/layered_read.rs` (`DocumentRef` / shared-collection qualified reads and `l0_cards_carry_declared_metadata_and_rank_from_document_rows`)
- `crates/mindcore-consumer-tests/tests/empirical_truth_probe.rs` (30-case deterministic empirical truth probe)
- `.agents/specs/architecture/facade.md` and `.agents/specs/architecture/knowledge-layered-read-contract.md`
- `crates/mindcore-spi/src/frame.rs::RetrievalMod`

## Alternatives considered

- **Vector-only.** Good recall on paraphrase, simple pipeline. Rejected: exact identifiers and rare terms are the highest-value queries for a rule corpus, and a nearest-neighbour search answers them unreliably.
- **Lexical-only.** Predictable, no extension needed, cheapest. Rejected: it fails the paraphrase case outright, and adding a synonym layer by hand moves the maintenance cost into a glossary nobody updates.
- **One global index with a post-filter.** Simplest isolation code. Rejected: the top `k` can be entirely outside the caller's Mind, so the answer is truncated before the filter; the failure is silent and load-dependent.
- **A partitioned vector table now.** Better asymptotics on large collections. Rejected as premature: it needs its own delete and identity handling, and its benefit over a filtered scan is unmeasured on this corpus. It stays the documented fallback behind the measured gate.
- **Add raw channel scores after normalisation.** Familiar hybrid. Rejected: BM25 and cosine are not comparable, normalisation depends on the candidate set, and the order becomes unstable across Minds.
- **A model reranker over the fused top set.** Rejected for the default path: nondeterministic, per-query cost, and it would put a provider call on the zero-LLM fast path. Re-ranking survives only as a `RetrievalMod` that must win its own ablation arm.
- **Pool term statistics across Minds for better BM25.** Rejected: it makes one Mind's corpus a ranking input to another's, which is an isolation breach that access checks cannot see.
- **Vector optional per deployment.** The earlier wording. Rejected: a deployment-level switch lets a whole surface silently serve weaker ranking; making the vector an optional per-call input keeps each frame's ranking explainable from its own inputs.
- **Let a RetrievalMod filter hard constraints.** Rejected: hard constraints are a reserve the frame loads whole; a Mod that could drop them would be a bypass of the reserve.
- **A third retrieval channel for linked evidence (the router inputs).** One funnel. Rejected: a third channel is a new decision, not a degrade; and the linked-evidence walk itself is rejected — no reverse edge is written — so there is nothing to rank beside the two channels (`2026-12-02-linked-evidence-hydration.md` (rejected)).
- **Deliver "FTS5 + `sqlite-vec` + ACT-R" as the retrieval tier (the router inputs).** Three mechanisms as one. Rejected: an FTS table and a partitioned vector index are accelerator forms behind their measured gates, and ACT-R is a default-off Mod behind its own ablation; none is delivered and none is a channel (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`).
- **A model-backed router as a `RetrievalMod`, or as a third channel.** Reuse the seam. Rejected: the seam is pure and calls no model; the router is a separate post-gate operation over the ranked soft candidates and never changes the visible-candidate set (`2026-12-02-active-recall-router-capability.md`).

## Consequences

- **The two indexes drift from the corpus.** Mitigation: both are rebuilt from the same section rows in one projection step; a rebuild is the repair, not a reconciliation.
- **Lexical-only ranking may miss the recall gates the vector channel was meant to satisfy.** Mitigation: a call without a vector is a declared input, readiness flags say which channel served, and the post-gate recall gates decide whether the vector channel is required for a deployment rather than assumed.
- **Embedding model changes are disruptive.** Mitigation: the actual embedding identity and the projection mode are checked separately, a provider/model/version/dimension change never compares old and new vectors, and the baseline projection is retained so fallback needs no model call or reindex.
- **Prefix context may lower recall or inflate storage.** Mitigation: a short ancestor-path prefix is measured with and without it, and the result decides.
- **The visible predicate and its statistics may be expensive.** Determining the visible set and computing statistics over it costs more than a Mind-wide statistic. Mitigation: both are computed over the filtered candidate set in the same pass, measured on the largest bucket, and never replaced by Mind-wide statistics, which would let a hidden document change a visible order.
- **Document-level and section-level indexes can disagree.** A document enters L0 on its summary while its section text has changed. Mitigation: both indexes are written in the same projection step from the same document version.
- **The measurement corpus may not represent real documents.** Mitigation: the harness accepts a real export as an additional input and reports both.
- **The embedding projection can drift from the visible body.** A rebuild and a reindex could embed different text. Mitigation: one projection function serves both, the input digest is over the projected text, and a parity test compares the digest from a rebuild with the digest from a reindex.
- **The lexical index may be unavailable in a thin build.** Mitigation: readiness flags say which channels a deployment serves, and a search over a build without the vector channel still ranks lexically rather than failing.
- **A RetrievalMod boundary stated here diverges from the mod boundary record.** Mitigation: this record states only what a `RetrievalMod` may not touch; slot kinds, state sovereignty and ablation rules live in `2026-12-02-zero-mod-core-kernel-boundary.md`, which wins on conflict.
- **Naming a router and ACT-R beside the two channels invites a third channel.** Mitigation: each is named apart here — a selection, a Mod — and each has its own record; the inputs' linked-evidence path is rejected rather than named beside them.

The same-name proposed record owns every unfinished acceptance criterion. This implemented record does not mark those criteria complete.
