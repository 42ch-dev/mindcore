# ADR: Methodology-driven multi-reasoner production turns source material into a consumable Mind through the existing write boundaries
Status: proposed — the consumer journey and scope are agreed, but the producer, durable journal and multi-role workflow are not implemented; the long-context engine and Durable Jobs remain later work
Date: 2026-12-08
Scope: The source-material-to-Mind production journey; built-in versioned methodology; extractor and reviewer roles; bounded revision and source anchors; automatic settlement; a synchronous resumable MVP; and the boundary between this increment, the existing batch programme, the Zero-Mod kernel and later Durable Jobs
Related: `2026-12-02-batch-production-and-capability-degrade.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-05-public-crate-release-boundary.md`
Self: `.agents/adr/proposed/architecture/2026-12-08-methodology-driven-mind-production.md`

## Problem

The current consumer surface can capture one already-authored Memory candidate and decide whether to settle it. It cannot turn a corpus and a user's statement of intent into a Mind. A host must currently author every candidate, construct its provenance, submit each write and reconcile the receipts itself. The existing `absorb` workflow cannot fill this gap: its model output chooses promote, update or dismiss over an already-captured candidate; it does not extract new Memory content from raw material.

This missing producer is the prerequisite for the owner's consumer validation. A Mind populated only by hand-written captures does not prove that a large body of material can become durable, reviewable and consumable knowledge. The production path must also preserve the property that makes the result worth consuming: every claim can be traced to the source document version and exact bytes.

The existing batch and long-context records already name the wider direction. They do not settle the first usable increment, the role split between models, or how a user's goal selects what is extracted. Building the full asynchronous engine now would hide the consumer journey behind scheduling infrastructure. Reusing only the existing candidate workflow would leave extraction and source-document production to every host.

## Proposal

**The product journey is material plus intent to a consumable Mind.** The host supplies UTF-8 Markdown or plain text and a statement of what the resulting Mind should contain or help the user understand. Mindcore supplies a built-in, versioned methodology and the prompt skeletons for extraction and review. The consumer does not have to author an extraction prompt to use the default path.

**Production has two independently bound reasoner roles.** Each run names an extractor reasoner, a reviewer reasoner and methodology version. The extractor produces candidate Memory claims over admitted source chunks. The reviewer accepts, rejects or performs bounded revision. A revision may clarify, deduplicate or merge claims from the same admitted chunk, but may not introduce a fact that has no source in that chunk. Both roles emit output that is validated against closed schemas before it can reach a write boundary.

**Source documents are durable inputs, not transient prompt context.** The original material is written as Mind documents through the existing document gate and batch receipt. Extraction items bind to document id, version, chunk id and exact byte span with its digest. The production journal binds the run to the input digests, methodology version and role outputs. A claim whose source cannot be resolved is refused, not silently treated as grounded.

**Automatic settlement is policy-controlled.** The default remains conservative. The automatic production mode injects a policy that authorizes reviewer-approved items to settle through the existing Memory capture and review boundaries. Rejected, pending and failed items remain visible in the final production report. Automatic production does not create another write path, and no model output bypasses grants, revision checks, idempotency or receipts.

**The human consumes the final result.** This increment does not require per-candidate human review. The final report presents produced records, rejected proposals and reasons, pending work and failures. Human scoring and annotation of that report are a separate feedback capability; a score is not itself a Cognition record.

**The MVP is synchronous, bounded and resumable.** One call drives deterministic chunking and a bounded number of extractor/reviewer calls. A producer-side durable journal records run, chunk, role output, decision and digest state. It stores no Memory or Knowledge and is never a writer of those assets. After interruption the host can reopen the store and resume the same run; completed chunks are not sent to a model again and committed writes replay through their existing receipts. Failed or partial runs report their state rather than claiming completion.

**The increment delivers documents and Memory only.** Facts, Cognition synthesis, asynchronous scheduling, cancellation, long-context packing, binary document parsing, scoring storage and usage telemetry are outside this increment. The public journal and run identifiers are designed so a later Durable Jobs executor can drive the same state machine without changing the production artefacts or consumer contract.

**The kernel boundary does not move.** The pipeline composes provider and write-boundary capabilities above the Zero-Mod kernel. It adds no model call to `assemble_mind_frame`, no Mod loader, no `mod_state` store and no consumer-specific vocabulary to Layer A or B. The long-context `DistillationMod` remains the later expansion of this producer, not an implementation alias for the MVP.

**This is a functional MVP, not release execution.** It requires no version bump, package publication, registry, tag or release gate. Those remain owner-managed work after the functional consumer journey is complete.

## Alternatives considered

- **Expose `absorb` as the batch producer.** It reuses an existing workflow name, but the workflow only settles an existing candidate. Its model cannot author new Memory content, and capture replay deliberately does not rerun reasoning. Using it as the extractor would either change its contract or leave the actual producer undocumented in each host.
- **Require the host to implement extraction and methodology.** Maximum flexibility and no new product surface. Rejected as the MVP: every consumer would rebuild prompt design, role coordination, source mapping and recovery, and the owner would validate host scaffolding rather than Mindcore's capability.
- **Build the full asynchronous long-context engine first.** It matches the eventual direction and supports very large corpora. Rejected for this increment: scheduling, pause/cancel, distributed workers and packing would precede evidence that the extraction and review methodology produces useful Minds.
- **Let one reasoner use different prompts for both roles.** Simpler provider configuration. Rejected: extraction and review have different responsibilities and may need different models; the run must be able to bind each role explicitly.
- **Let the reviewer rewrite claims freely.** More apparent correction power. Rejected: unbounded rewriting breaks the source boundary and makes the final Memory depend on facts that were never supplied. Bounded revision preserves usefulness while keeping every final claim anchored.
- **Write extractor output directly into Memory.** Fewer steps and lower latency. Rejected: it bypasses the candidate/review policy boundary and makes model errors durable without the existing receipt and validation semantics.
- **Keep the raw material only in the producer journal.** Less document machinery. Rejected: the material is part of the Mind the user intends to consume and the authority against which claims are verified. A transient log is not a substitute for durable source documents.
- **Persist a run journal in a new generic job table.** One storage mechanism for every future job. Rejected for this increment: the production state machine and its chunk-level needs are not yet known. A dedicated producer journal is narrower; the later Durable Jobs design may wrap or replace its executor without becoming a second asset writer.
- **Ship human review for every candidate.** Familiar and conservative. Rejected as the default product journey: it does not solve the owner's large-corpus problem. Policy-controlled automatic review is required, while pending and rejected outcomes remain inspectable.
- **Implement the whole post-gate batch programme now.** One coherent delivery. Rejected: this increment proves the consumer journey first. It neither implements nor closes the wider per-family batch, degradation and long-context acceptance criteria in the existing batch record.

## Acceptance criteria

- A host can supply a UTF-8 Markdown corpus and a plain-language intent through the public consumer surface, without constructing adapter requests, transactions or wire internals.
- The corpus is persisted as Mind documents through the existing document gate; the run records stable chunk identities and verifiable source spans.
- The default methodology and both role prompts have explicit versions recorded in the run and production report.
- Extractor and reviewer reasoners can be different implementations and are bound per run.
- A reviewer can accept, reject or revise within the supplied chunk; an ungrounded revision or invalid source anchor refuses the item.
- Automatic settlement uses an explicit policy and the existing Memory write boundaries; the final report accounts for every item as produced, rejected, pending or failed.
- Interrupting a run and resuming it after reopen does not repeat completed model calls or duplicate committed Memory.
- The resulting Memory can be recalled and read as records after reopen, with the source document remaining resolvable. Cognition read is verified separately against its Knowledge carrier and is not a projection of produced Memory.
- An independent external consumer crate exercises this journey using public APIs only.
- No production operation writes Memory, Facts, documents or Cognition directly from the producer journal.
- The implementation adds no model call to frame assembly and no Mod loader or `mod_state` store.
- The deferred Durable Jobs, feedback scoring, usage telemetry, Facts/Cognition production and binary-format work each have a tracked issue or roadmap owner before the increment is considered fully specified.

## Risks

- **A corpus-sized synchronous call can be slow or expensive.** The MVP bounds chunk size and concurrency and persists progress, but the caller can still pay for a long run. Durable Jobs and cost controls remain explicit follow-up work; the implementation must not imply that they already exist.
- **Methodology quality is not guaranteed by schema validation.** Closed schemas and anchors prove shape and traceability, not that a claim is semantically correct. The final report and later scoring loop are necessary to evaluate and improve the built-in methodology.
- **Two model roles multiply provider dependencies and failure modes.** Bindings are explicit per run and the journal distinguishes role failures. A missing role provider refuses the run rather than silently using a different role.
- **Source anchors may be structurally valid but not semantically supportive.** The production validation checks resolution and digest equality; groundedness review remains the reviewer's responsibility and is reported as such. A stronger write-path evidence sensor is separate work.
- **A producer journal can drift from committed assets.** It is not the write authority. Every settlement reads the existing receipt, and uncertain outcomes remain uncertain until reconciled; the journal never infers success from a model response.
- **The narrow MVP could become a permanent parallel pipeline.** Its contract is explicitly a synchronous executor over reusable methodology, validation and write boundaries. The later long-context and Durable Jobs work must reuse these artefacts rather than create a second producer.
