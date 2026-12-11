# ADR: Lexical and vector retrieval over one visible candidate set, fused by rank
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-11-27
Related: `2026-11-27-derived-knowledge-indexes.md`, `2026-11-27-layered-knowledge-retrieval.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`

## Problem

A lexical index alone misses paraphrase: a question phrased differently from the document returns nothing, and the reader concludes the rule does not exist. A vector index alone misses exact tokens: identifiers, version strings, error codes and rare terms are exactly the queries where a nearest-neighbour search is least reliable, and the answer must be the section that literally names the symbol.

Mixing both carelessly creates a worse failure. If one index ranks globally and the Mind or subtree filter is applied afterwards, the top results are consumed by rows the caller may not see, and the filtered answer is short or empty even though the corpus is full. Mind and subtree filtering is not per-item disclosure: a row can belong to the right Mind and still be one the caller may not read, and filtering for that after `k` hides rows *and* leaks their effect through the count. If term statistics are computed across Minds, one Mind's corpus changes another Mind's ranking, which breaks isolation in a way no access check would catch. And if sections are ranked before documents, one long document can fill every candidate slot, so a document whose summary matches strongly never reaches the navigation layer.

Two product invariants raise the stakes. **Zero-lag retrieval-time revocation** requires that authentication, grant liveness and revocation checks run before any cache or index is consulted, so a revoked policy never re-enters context; a predicate evaluated after ranking cannot promise that. **Deterministic frame assembly** requires that the same input, snapshot and cursor set produce the same ranking with no model call on the fast path; fusion that depends on a reranker or on a per-deployment provider cannot promise that either.

Before the delivered subset recorded in the same-name implemented record, S5 had delivered the per-tenant projection rows — `documents`, `sections`, `document_index`, `section_index`, `vectors` and the cursors (`migrations/0005_projection.sql`, `2026-11-27-derived-knowledge-indexes.md`) — as token/JSON and BLOB rows, but no ranked `search` or fusion existed. That subset selected the retrieval strategy; the remaining acceptance criteria below cover document/section ranking and evaluation.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-11-27-hybrid-knowledge-index-strategy.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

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
- **A third retrieval channel for linked evidence (the router inputs).** One funnel. Rejected: a third channel is a new decision, not a degrade; and the linked-evidence walk itself is rejected — no reverse edge is written — so there is nothing to rank beside the two channels (`2026-12-02-linked-evidence-hydration.md`).
- **Deliver "FTS5 + `sqlite-vec` + ACT-R" as the retrieval tier (the router inputs).** Three mechanisms as one. Rejected: an FTS table and a partitioned vector index are accelerator forms behind their measured gates, and ACT-R is a default-off Mod behind its own ablation; none is delivered and none is a channel (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`).
- **A model-backed router as a `RetrievalMod`, or as a third channel.** Reuse the seam. Rejected: the seam is pure and calls no model; the router is a separate post-gate operation over the ranked soft candidates and never changes the visible-candidate set (`2026-12-02-active-recall-router-capability.md`).

## Acceptance criteria

- Before the gate the candidate set is the admitted scope's primary collection only: a document in a shared collection is not a candidate, and no result carries `document_ref`; both arrive with S6 and the extension carriers.
- Updating or deleting a shared document by qualified `document_ref` will change only that document's bytes, vectors and history; the Mind's same-id document, vectors and history stay unchanged. Scores and ranks will be recomputed from the new visible candidate set. An unqualified write cannot target the shared collection, and a missing shared write grant is refused.
- A query whose terms match no section lexically but whose vector is near a section will return that section; a query naming an exact identifier will return the section that contains it.
- L0 will be ranked from the document-level index: a document whose summary matches strongly will enter L0 even while a longer document supplies most section hits; a section search will return only sections of the documents L0/L1 selected, capped per document.
- Every search result will carry `document_ref {collection, entry_id}`; with a pre-existing `spec.policy` Fact and a shared document of the same id, each result will be distinguishable and addressable, and no result will be ambiguous.
- A model-enhanced input will carry its model, prompt and input digest in its projection-mode identity; with that artifact absent or failing, the fallback will produce the same deterministic input and ranking as before the enhancement under the same active embedding identity.
- Enabling model enhancement will keep the baseline projection and its vectors; invalidating or failing the artifact will restore the exact pre-enhancement deterministic ranking under the same active embedding identity, without a model call or reindex. Retired non-baseline identities may be removed by maintenance, never the baseline.
- Post-gate (S6 consumer): a route never changes the visible-candidate set; an ACT-R ordering, if loaded, changes the order of soft `M2` candidates only and is recorded as a Mod's ablation, never as a channel.
- No partitioned index will exist before a recorded measurement shows the scalar form missing its gate.
- Document Recall@5 ≥ 0.85, MRR@10 ≥ 0.75 and Section Recall@10 ≥ 0.70 on the labelled question set, measured by the lifecycle evaluation (`2026-12-02-gated-knowledge-lifecycle-after-s5.md`).

## Risks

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
