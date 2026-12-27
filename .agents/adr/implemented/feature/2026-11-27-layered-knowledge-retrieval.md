# ADR: Knowledge is read in three layers, with history as a separate cold path
Status: implemented — the delivered subset is the standing decision; unfinished acceptance remains in the same-name proposed record
Date: 2026-11-27
Related: `2026-11-27-derived-knowledge-indexes.md`, `2026-11-27-hybrid-knowledge-index-strategy.md`, `2026-11-27-stable-section-identity-and-drift.md`, `2026-11-27-spoke-knowledge-protocol-gaps.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-soft-procedure-slot.md`, `2026-12-27-cjk-tokenizer-and-query-ranked-recall.md`

## Problem

Originally, knowledge entries entered the context pack whole, cut at a token budget (`recall_context`, `crates/mindcore-sqlite/src/knowledge.rs`; query-ranked packing now ships under `2026-12-27-cjk-tokenizer-and-query-ranked-recall.md`). That is affordable while documents are small and the collection is short. It stops being affordable when a Mind holds hundreds of dense documents: the pack either carries documents the task does not need or overflows the budget and truncates the one it does, and a whole document spends most of its tokens on text that no decision depends on.

Shrinking documents into fixed chunks trades one failure for another: BM25 statistics on short chunks are unreliable — the current implementation computes IDF over one authorised page — and a chunk has no outline, so the reader cannot see whether the document as a whole contradicts it.

There is a third problem. History and current text have different semantics: history is immutable, appendix-shaped, and read to answer "why"; current text is what a task must obey. Mixing them in one ranked surface makes a stale revision compete with a live rule, and it puts history into an index that is meant to be disposable.

The three layers are a fixed core of the refactor, not an open question. What is open is their return shape and how a span is addressed, and that is what this record fixes. Two things have changed since it was first written. S5 delivered the substrate the layers read from — per-document projections, `sections` with id, title, kind, position, byte range, span digest and size, and container derivation under an authorization fingerprint (`2026-11-27-derived-knowledge-indexes.md`) — so those are no longer proposals; S6/M19 delivered the admitted read set, collection-qualified reads and release, and M23 wp1 delivered the history cold path. Only the Stage 1 benchmark gate remains open. And the product direction placed a gate before any further thickening: the layers are not one of the five candidate invariants the Stage 1 benchmark measures, so building them into the benchmark's treatment arm would make the measured delta "five invariants plus layering". The remaining post-S7 lifecycle work therefore waits behind the Stage 1 benchmark gate, which is still open; Phase 1A takes from this record only what its frame cannot run without.

## Decision

Knowledge reads expose L0 cards, bounded L1 navigation/outlines and pinned L2 spans. L0 cards carry declared metadata and rank from document-level rows, and L0 and L1 bytes are identical across two processes (`crates/mindcore-runtime/tests/layered_read.rs`). Container navigation derives from canonical child versions without a container commit; scope admission limits shared children; hydration verifies digests and never changes a pinned handle into `ViewStale`. History is a separate cold path with collection-qualified reads and hidden-side suppression.

Two-stage L0-to-section scoping and cross-host byte equality remain proposed in the same-name `proposed/` record.

### Implementation evidence

- `crates/mindcore-runtime/src/spoke/{served_knowledge.rs,served_history.rs}`
- `crates/mindcore-runtime/tests/{layered_read.rs,history_cold_path.rs}` (`l0_cards_carry_declared_metadata_and_rank_from_document_rows`, `l0_and_l1_bytes_are_identical_across_two_processes`)

## Alternatives considered

- **Keep whole-entry packing (the status quo).** Cheapest to ship, no read path change. Rejected because cost per accepted task grows with the collection, no citation is possible, and a document that is mostly irrelevant displaces one that matters.
- **Flat fixed-size chunks with lexical retrieval.** Simple and cheap. Rejected: chunk statistics are unreliable, a chunk cannot be checked against its document's constraints, and hydration would return fragments no section owns.
- **Model-generated summaries as the authoritative L0/L1 view or as part of the write gate or baseline ranking.** Rejected: nondeterministic output, a summary that drifts with no event, a per-write model cost, and no stable cache key. The optional model-generated abstract remains allowed only as the separate derived artifact described in the Proposal, with model/prompt/input provenance and deterministic fallback; the deterministic L0/L1 view will always come from declared metadata, AST and compiler version.
- **Always hydrate L2.** Maximum fidelity. Rejected: it is the current cost problem with more round trips.
- **One unified surface including history.** Rejected: a historical revision would compete with a live rule in ranking, and the index would stop being disposable because pruning would change results.
- **Fixed-length byte windows over the document.** Rejected: windows cross section boundaries, so a handle cannot name an owner and drift cannot be attributed.
- **A single "view level" that returns a fully packed context.** Rejected: it hides where the tokens went and makes truncation invisible to the caller.
- **Escalate hard constraints through the layers like any other section.** One rule for every section. Rejected: a rule that must wait behind a card and an outline can be pruned by a budget, and a pruned rule is exactly the silent truncation the reserve exists to prevent.
- **Build S6 into the Stage 1 treatment arm.** Faster path to the cost goal. Rejected: the layering is not one of the invariants under test, so the delta would no longer be attributable; S6 waits for the gate.
- **Stop before an oversized first entry with no continuation.** Honest refusal. Rejected: with nothing emitted there is no last position; a continuation would loop on the same entry or silently lose the remainder, and the document's later sections would be unreachable. The explicit descriptor advances the continuation and keeps every later entry reachable.

## Consequences

- **L1 may omit the deciding detail.** L1 carries only section titles, kinds, positions and sizes, so the reader may have to hydrate L2 to decide, and the saving shrinks. Mitigation: the L1 first-pass closure rate is a reported metric of the lifecycle evaluation (owner S6, measured S12); if it stays low, the remedy is a grammar and compiler decision that declares more per section, not a field S6 invents.
- **Derived container views can be stale or too abstract.** Mitigation: they are recomputed from child versions after catch-up, their cache key names those versions, and the optional model abstract has a deterministic fallback.
- **Handle explosion.** A caller may retain thousands of handles. Mitigation: handles are small value tuples, and a stale handle is answered as not found rather than resolved by search.
- **Deleted documents.** A handle for a deleted document will not hydrate as current text, while its history stays replayable. Mitigation: the two paths answer differently and say so; deletion does not erase history.
- **Over-fetching L2.** A caller can defeat the model by asking for every span. Mitigation: the frame counts hydrated bytes per task, so over-fetching shows up in the cost metric rather than hiding.
- **L1 grows with the section count.** Each section carries an id, title, kind, position, byte range, digest, size and a handle, and the grammar sets no document size limit. Mitigation: the `B_L1` budget and truncation rule above — entries are emitted in position order until the budget is reached, the response reports `truncated`, the omitted count and a continuation position, no document is refused, and hard constraints never depend on an L1 entry.
- **Pinned hydration can outlive a grant.** A caller may hold a handle for a version it could see when the handle was made. Mitigation: a handle is not a capability — every hydration re-checks the caller's current scope for that document and version, so a revocation takes effect immediately and the answer is the same as for an absent item.
- **Token accounting.** The current estimate is a serialised-length approximation. Mitigation: the frame records a tokeniser count, and spans are counted where they are hydrated.
- **The narrow reader hardens into a second read path.** Mitigation: its scope is closed in the hard-constraint record, and S6 replaces it rather than growing beside it; the gated lifecycle records the replacement as S6's first deliverable.

The same-name proposed record owns every unfinished acceptance criterion. This implemented record does not mark those criteria complete.
