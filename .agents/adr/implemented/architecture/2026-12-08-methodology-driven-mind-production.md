# ADR: Methodology-driven production turns source material into a consumable Mind through the existing write boundaries

Status: implemented — the public facade now produces anchored Memory from material and intent, with a synchronous resumable run and a persisted report
Date: 2026-12-08

## Problem

The consumer surface could capture one already-authored Memory candidate and decide whether to
settle it. It could not turn a corpus and a user's statement of intent into a Mind. A host had to
author every candidate, construct its provenance, submit each write and reconcile the receipts
itself. The existing `absorb` workflow could not fill the gap: its model output chooses promote,
update or dismiss over an already-captured candidate; it does not extract new Memory content from
raw material.

A Mind populated only by hand-written captures does not prove that a large body of material can
become durable, reviewable and consumable knowledge. The production path also has to preserve the
property that makes the result worth consuming: every claim traces to a source document version and
exact bytes. Building the full asynchronous engine first would hide the consumer journey behind
scheduling infrastructure; leaving extraction to each host would make the owner validate host
scaffolding instead of Mindcore's capability.

## Decision

**The product journey is material plus intent to a consumable Mind.** A host supplies UTF-8 plain
text or Markdown and a statement of what the resulting Mind should contain, imports it through the
existing document gate, and starts one production run over that import. The runtime supplies the
built-in, versioned `mindcore-source-memory-v1` methodology: fixed extractor and reviewer prompt
skeletons, closed output schemas and source-bound validation. A consumer does not author an
extraction prompt to use the default path, and the run and report record the methodology and prompt
generation every reply was validated under.

**Production has two independently bound reasoner roles.** A run names an extractor reasoner, a
reviewer reasoner and a settlement policy. The extractor produces candidate claims over admitted
source chunks; the reviewer accepts, rejects or performs bounded revision within the same chunk. A
revision may replace a claim's kind or text but not move its anchor or introduce a fact the chunk
does not carry. Both roles answer closed schemas; a reply naming another chunk, a span outside it,
an undeclared member or a replacement anchor is refused before any proposal or record exists.
Because the two roles use different task kinds over the existing `Reasoner`, one provider
implementation can serve both without a new model seam.

**Source documents are durable inputs and the anchor resolves to exact bytes.** The import writes
through the existing document batch gate and keeps the pinned `(entry_id, version, digest)`. The run
journal binds the immutable manifest — request, intent, subject, methodology, role descriptors,
policy, concurrency bound, chunk version and the ordered sources — and every chunk carries a
half-open byte span, its BLAKE3 digest and a derived `chunk_id` under `utf8-lines-v1`. Source bytes
are rebuilt contiguously from the stored versions; a role never reads material the journal does not
name.

**Automatic settlement is policy-controlled and uses the existing boundaries.** The host binds the
policy hook its `PolicyDescriptor` names; the default path binds an automatic policy that answers
`AutoSettle`. Accepted and revised claims are captured through `entry::batch::memory` and settled
through the existing candidate review boundary under a stable per-proposal identity, so a policy
`Reject` evaluates an **already captured** candidate and drops it through review: the candidate is
consumed, no record is written, and the drop is reported with the policy's reason. Only a model
reviewer rejection bypasses capture entirely. `RequireHumanReview` leaves the proposal pending with
its candidate and is never retried automatically. Settlement itself stages the review decision, the
candidate consumption and the pending receipt in one transaction, publishes the owed targets before
that staging commits, and settles the receipt on a second transaction; an interruption between them
leaves a pending receipt whose publication is already out, and recovery settles that staged receipt
under its recorded decision after re-checking the caller's live candidate-review and
records-write admission. No model output bypasses grants, revision checks, idempotency or receipts,
and production adds no second write path.

**The run is synchronous, bounded and resumable.** One call drives the journaled run: unfinished
chunks are extracted and reviewed outside any storage transaction, keeping at most the manifest's
concurrency bound of role calls in flight within that supported maximum, and each validated reply is
checkpointed as soon as it completes so a slow later call never withholds an earlier durable one.
Settlement runs one proposal at a time. The journaled manifest is re-validated before any advance: a
handle without the journaled collaborators, a rebound descriptor or a missing journal publisher
refuses a run that still has work before the first model call. A refused **fresh** start has already
journaled its declared run, so that refusal leaves the run declared and unadvanced; a refused resume
leaves the existing run exactly as it was. Every other fresh-start refusal happens before anything is
journaled: the run id domain, the projection that must name the receipt's complete ordered committed
sources, the methodology and the concurrency bound are all checked before the run row is written, so
a fresh start refused for one of them journals nothing. A stored run naming an unsupported
methodology or an out-of-range bound is refused before any model call and stays exactly as it was
journaled.

**The report accounts for every item and is the terminal answer.** It is built only from journal
rows — chunk recovery states, both role output digests, and every proposal's kind, text, anchor,
reviewer decision and reason, outcome, detail, candidate and record ids — and is persisted in the
same statement that marks the run terminal. That statement is the pass's own end marker: a run whose
terminal state does not accompany a report is mid-pass, so nothing may answer its earlier report as
final. A resume that finds every chunk terminal but no report for the ended pass rebuilds the report
from the journal and marks the run terminal, without replaying a role call or a settlement.
`completed` requires complete terminal accounting; mixed or unresolved work is `partial` or `failed`,
and an absent reviewer output is reported as absent rather than fabricated. `ingest_status` answers
the persisted report after reopen.

**Restart resumes the same run without repeating or duplicating.** A completed extractor or reviewer
checkpoint is revalidated and never called again. An uncertain capture or review reuses its original
proposal identity and receipt, so a resumed attempt resolves the recorded outcome instead of writing
a second Memory. A run that still has work refuses to resume without its collaborators; a run with
nothing left answers its journal unchanged.

**The increment delivers documents and Memory only.** Facts, Cognition synthesis, scoring storage,
usage telemetry, asynchronous scheduling, cancellation, long-context packing and binary parsing are
outside it. Produced Memory is consumed through `recall` and record read, and `cognition_read`
remains an independent read of the Knowledge carrier: production neither writes nor projects into
the carrier. A producer journal row is never evidence of a committed asset.

**The kernel boundary does not move.** The pipeline composes provider and write-boundary
capabilities above the Zero-Mod kernel. It adds no model call to frame assembly, no Mod loader, no
`mod_state` store and no consumer-specific vocabulary to Layer A or B. The public journal and run
identities are shaped so a later Durable Jobs executor can drive the same state machine without
changing the artefacts or the consumer contract.

## Alternatives considered

- **Expose `absorb` as the batch producer.** It reuses an existing workflow name, but the workflow
  only settles an existing candidate. Its model cannot author new Memory content, and capture replay
  deliberately does not rerun reasoning. Using it as the extractor would change its contract or
  leave the actual producer undocumented in each host.
- **Require the host to implement extraction and methodology.** Maximum flexibility and no new
  product surface. Rejected as the MVP: every consumer would rebuild prompt design, role
  coordination, source mapping and recovery, and the owner would validate host scaffolding rather
  than Mindcore's capability.
- **Build the full asynchronous long-context engine first.** It matches the eventual direction and
  supports very large corpora. Rejected for this increment: scheduling, pause/cancel, distributed
  workers and packing would precede evidence that the extraction and review methodology produces
  useful Minds.
- **Let one reasoner use different prompts for both roles.** Simpler provider configuration.
  Rejected: extraction and review have different responsibilities and may need different models; the
  run has to bind each role explicitly.
- **Let the reviewer rewrite claims freely.** More apparent correction power. Rejected: unbounded
  rewriting breaks the source boundary and makes the final Memory depend on facts that were never
  supplied. Bounded revision preserves usefulness while keeping every final claim anchored.
- **Write extractor output directly into Memory.** Fewer steps and lower latency. Rejected: it
  bypasses the candidate/review policy boundary and makes model errors durable without the existing
  receipt and validation semantics.
- **Keep the raw material only in the producer journal.** Less document machinery. Rejected: the
  material is part of the Mind the user intends to consume and the authority against which claims
  are verified. A transient log is not a substitute for durable source documents.
- **Persist a run journal in a new generic job table.** One storage mechanism for every future job.
  Rejected for this increment: the production state machine and its chunk-level needs are not yet
  known. The dedicated `ingest_runs`, `ingest_chunks` and `ingest_proposals` tables in the authority
  database are narrower; a later Durable Jobs design may wrap or replace the executor without
  becoming a second asset writer.
- **Ship per-candidate human review as the default.** Familiar and conservative. Rejected: it does
  not solve the large-corpus problem. Policy-controlled automatic settlement is the default, while
  pending, rejected and failed outcomes remain inspectable.
- **Implement the whole post-gate batch programme now.** One coherent delivery. Rejected: this
  increment proves the consumer journey first. It neither implements nor closes the wider per-family
  batch, degradation and long-context acceptance criteria in the existing batch record.

## Consequences

- A consumer now gets a vertical result from public calls alone: import, start, reopen, resume,
  read the report and recall the produced records. The external crate
  `crates/mindcore-consumer-tests/tests/material_to_mind.rs` asserts exactly that journey with mock
  reasoners, and `source_ingest.rs` keeps the source-fidelity and reopen contract.
- The runtime owns prompt and schema evolution. Changing a skeleton or schema bumps the methodology
  prompt generation; the report records both versions, so a later run is distinguishable without
  rewriting an earlier one.
- Two model roles multiply provider dependencies and failure modes. This is accepted: bindings are
  explicit per run, a missing or rebound provider refuses before any call, and the journal
  distinguishes role failures. A failed review leaves the extractor checkpoint reusable.
- A corpus-sized synchronous call can be slow or expensive. Chunk size and concurrency are bounded
  and progress is journaled, but cost control and asynchronous execution remain Durable Jobs
  follow-up work; the implementation does not imply they exist.
- Closed schemas and anchors prove shape and traceability, not semantic truth. Whether the bytes
  support a claim stays the reviewer's judgement and is reported; a stronger write-path evidence
  sensor is separate work. The report exists so a later scoring loop can evaluate the methodology.
- The producer journal can drift from committed assets. The journal is not the write authority:
  settlement reads the existing receipt, an uncertain outcome stays uncertain until reconciled, and
  a run is never inferred successful from a model reply or a journal flag alone.
- The MVP could become a permanent parallel pipeline. Its contract is a synchronous executor over
  reusable methodology, validation and write boundaries; later long-context and Durable Jobs work
  must reuse these artefacts rather than create a second producer.
- A single-writer process guard refuses concurrent start/resume of one run. Cross-process executor
  leases are Durable Jobs scope, and a crash between a provider reply and its checkpoint may repeat
  that one call; a completed checkpoint is never repeated.
- The increment requires no version bump, publication, tag or release gate. Distribution remains
  owner-managed work after the functional consumer journey, under the existing release ADRs.
