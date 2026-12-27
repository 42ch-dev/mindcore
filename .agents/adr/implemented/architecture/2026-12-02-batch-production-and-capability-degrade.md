# ADR: Batch production runs over the delivered batch gate per family, answers one receipt, and degrades explicitly when Batch is unavailable; the Stage 1 fixture producer is Phase 1A harness work, the product batch path is post-gate and the long-context engine is Phase 2
Status: implemented — sole standing record after proposed twin removal under 2026-12-26 scope pruning
Date: 2026-12-02
Related: `2026-12-08-methodology-driven-mind-production.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected), `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-consumption-acceptance-and-evaluation.md` (rejected), `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-27-per-document-versioning.md`, `2026-11-27-storage-agnostic-knowledge-seams.md`, `2026-11-27-dual-store-knowledge-boundary.md`, `2026-11-27-canonical-knowledge-format.md`, `2026-11-21-absorb-decision-log.md`, `2026-12-02-read-path-supersession-and-revocation.md`

## Problem

The product direction names `Batch` once, inside the capability rule — a missing `Reasoner`, `Embedder` or `Batch` degrades explicitly — and says nothing else about it. Not what it batches, not what degrades to what, and no algorithm for producing a large set of assets or test fixtures. The `Reasoner` and `Embedder` degrades map onto delivered behaviour: a configured `Reasoner` is optional and the frame never calls one; `Embedder` is the existing no-embeddings degrade. `Batch` has no delivered counterpart as a named capability — `MindCapabilities` carries `embedder`, `reasoner` and `policy_hook` and no batch field (`crates/mindcore-spi/src/lib.rs`).

The earlier design input does say what `Batch` degrades to, and the sources read it differently. The 2.0 engine and the full-loop specification read it as an *asynchronous batch processing* capability whose absence degrades to a rate-limited online pool — the long-context engine's execution shape. Neither describes a batch *write* over the delivered gate, which is what a large asset load needs and what the substrate already has for one family. Both readings are recorded here; the production one is decided, the processing one is placed in Phase 2.

The substrate has a batch write for one family. The controlled entry's related-document operation takes `n` candidates under one `operation_id` and one batch decision ref, publishes each document by its own compare-and-swap, answers per-document outcomes, and settles `committed` or `incomplete` (`2026-11-27-per-document-versioning.md`, `2026-11-27-machine-owned-knowledge-writes.md`). It is delivered. Facts, Memory and Cognition have no batch operation named as such, and no record says how a host writes a hundred of any of them as one admitted act. What exists is a related-set write and a per-item intent and receipt — neither is a production path for hundreds of items with anchors, revocations and provenance.

The first consumers are already scheduled. Stage 1 must load the dirty paired asset set — the Active Specs snapshot at cutoff, the Facts, the memory records — into a store for every arm, byte-identical, with the digests recorded (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`). The evaluation's buckets (`bucket-100`, `bucket-1k`, `.agents/specs/testing/eval-contract.md`) are a thousand documents produced into a store. The Phase 1B pilot's assets are produced the same way. None has a mechanism, a receipt or a stated relationship to the arms' "same digests" red line.

And the earlier design carries the long-context batch engine — four stages from 0-LLM packing to single-writer settlement — which the product direction gates behind Stage 1 as `mod-mrs-longctx`. Without a record that places it, its staging, resume and anchor checks are either rebuilt for Phase 1A, which is the over-frontloading the direction refuses, or lost.

## Decision

The product batch path answers a BatchReceipt per family over the delivered write boundaries. It preserves declared order and per-item anchors, records partial failures, rejects identity conflicts, supports sequential fallback and refuses unavailable atomic publication before writing. Correction rounds and receipt-backed resume are part of the delivered path.

This supersedes the proposal’s Phase 1A exclusion for implementation purposes; benchmark fixture production and the long-context engine remain separate.

### Implementation evidence

- `crates/mindcore-runtime/src/spoke/entry/batch.rs`
- `crates/mindcore-runtime/tests/batch.rs`
- `crates/mindcore-runtime/src/ingest.rs`

## Alternatives considered

- **Read `Batch` as batched model calls.** The provider-side reading. Rejected as this record's reading: nothing in production needs a model call, `embed_batch` is already the Embedder's own, and the asset loads need a write batch. A later record that needs provider-call batching writes its own; nothing here precludes it.
- **Adopt only the earlier design's reading — async processing, rate-limited pool.** Faithful to the source. Rejected as the whole answer: it says what the engine degrades to and nothing about how a hundred assets are written, which Stage 1 needs before any engine exists. Kept for Phase 2.
- **Build the long-context engine for the Stage 1 load.** One loader for everything. Rejected: the direction's own rule — do not rebuild the heavy engine before the increment is proven; Stage 1's assets are manual or semi-automatic imports, and the engine is Phase 2 on demand.
- **An import path for bulk loads.** One call. Rejected: the store has no import path by structure (`.agents/specs/architecture/knowledge-tenant-authority.md` §5.3); a bulk load is many writes through the one gate, and the gate is what gives each item its validation, anchor and receipt.
- **A new cross-family batch transaction.** True atomicity across families. Rejected: the dual-store rule forbids a cross-engine transaction, and a Mind-wide lock is what per-document versioning rejects.
- **A dedicated staging table in Phase 1A.** Resume from day one. Rejected: the delivered staging refs and the Memory candidate already are staging; a second staging home arrives with the engine in Phase 2, keyed as the earlier design keys it, and it is never a second writer.
- **Apply the Phase 1B egress policy as a Phase 1A ingest gate.** Safe by default. Rejected: Phase 1A ingest calls no model; making model egress a Stage 1 prerequisite is the over-frontloading the direction refuses. The write-grant check is the Phase 1A egress check.
- **Stop a batch at the first failure.** Less wasted work. Rejected: the retry set would depend on item order, and the producer would learn one failure per pass.
- **A batch-level anchor.** One anchor per batch. Rejected: an anchor names bytes; "the batch came from X" names none; per-item anchors are the only verifiable form.
- **Re-execute a replayed batch.** Simplest resume. Superseded for Memory: a `capture` or `review` carries an `idempotency_key` and resumes from `memory_receipts`, so a replay answers its recorded result and never re-executes, and Memory keeps no producer-journal row. Rejected for the rest: a decided document batch answers `AlreadyExists` and its receipt, and a re-executed Fact or Cognition item would double-write because those two families resume from the producer journal; a replay answers from the record, never from the effect.
- **A batch receipt that reports only done or failed.** Smaller receipt. Rejected: a host needs the per-item outcomes to retry the unpublished ones alone; the delivered document receipt already answers per document.
- **Skip anchors "for the loader".** Faster loads. Rejected: the Stage 1 assets are exactly the records U1 checks; an unanchored load makes Track U's provenance check vacuous.
- **Clean the dirty set on the way in.** Tidier data. Rejected: the set must retain its contradictions, its revoked-but-present entries and its squeeze cases (benchmark red line 1); the noise gate's skips are declared and recorded, and none of them may remove a required dirty case.
- **Make `in_flight` a sequential-fallback state.** Uniform states. Rejected: a sequential fallback has no decided-but-unsettled batch; claiming `in_flight` would promise a roll-forward that does not exist.
- **Require `atomic_multi_publish` for every batch.** Always all-or-none. Rejected: a read-only provider or a store without the capability would refuse every batch; atomicity is the caller's requirement, advertised and refused by name.
- **Build the product batch path for the Stage 1 load.** One loader for everything. Rejected: runtime batching would become a release dependency of an experiment that needs one deterministic load, and the layer under test would grow; the fixture producer reuses the delivered boundaries and this record's producer protocol, so the bytes are the same without the product path.
- **Promise visibility order for a document batch.** Ordered reads. Rejected: the gate moves heads in any order after the decision point; a visibility promise would need the shared lock the owner forbids.
- **A silent sequential fallback.** Transparent to the caller. Rejected: the direction's rule is an explicit degrade; a receipt that hides its mode hides that atomicity and `in_flight` were never available.
- **Backfill coverage as an autonomy gate.** Import done means ready. Rejected: it is a reported progress metric here; readiness is the hardening record's and orthogonal by design.
- **A graph-retrieval channel when the `Embedder` is absent.** The earlier design's degrade. Rejected: the retrieval channel is lexical and vector only; a third channel is a new decision, not a degrade.
- **Downgrade a strict request to the sequential fallback.** Keeps the call alive. Rejected: a sequence commits each valid document before the next is validated and cannot honour `require_atomic` or a document batch's total pre-decision refusal; a strict request is refused unless the caller explicitly chooses the weaker semantics.
- **Replay a Fact item from the document receipt.** One resume rule. Rejected: a Fact put answers a revision fence, not a request receipt, and the intent key is the document gate's; the pre-gate producer needs its own journal and the peer lookup is post-gate.
- **Reuse the batch id for a corrected set.** One id per set. Rejected: one id over two byte sequences turns a legitimate correction into `IDEMPOTENCY_CONFLICT` or a silent second set; the correction round is part of the identity.

## Consequences

- **The reading of `Batch` as production batching is this record's.** Mitigation: both readings are recorded with their sources and phases; a different reading is a new record with its own mechanism.
- **A batch that continues past failures writes `n − m` items the producer may not have wanted without the other `m`.** Kept: per-item outcomes and idempotent retries let the producer decide; a stop-at-first-failure would hide more than it protects.
- **Sequential fallback is slower and non-atomic.** Stated: the receipt's `mode` says so; the Stage 1 load is one-time and its cost is reported, not gated.
- **Large document batches hold credentials until settlement.** Delivered and recorded in per-document versioning; the sweeper completes or settles, and the decided-but-unsettled set is visible.
- **Cognition batch order is semantically load-bearing.** Mitigation: the receipt's order is the evidence; a producer that reorders changes the judgment, and the record says so.
- **A one-connection tenant pool serialises a large batch against every other write.** Stated: it is the delivered pool policy; the gated lifecycle already measures index backfill in batches of 100, and a batch's cost is reported there.
- **The recovered engine method may be stale against the then-current substrate.** Stated: it is Phase 2; its plan re-derives each stage before building, and its Phase 1B dependencies are named.

The former proposed twin was deleted under `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`; unshipped criteria remain incomplete and are not marked done here.
