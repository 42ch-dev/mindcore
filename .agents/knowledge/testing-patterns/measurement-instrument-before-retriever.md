---
module: tooling/eval
date: 2026-12-01
problem_type: testing_pattern
category: testing-patterns
severity: medium
plan_id: eval-corpus
applies_when:
  - A retrieval or agent benchmark is specified before its runner exists
  - A corpus mixes real documents with synthesized distractors
  - A metric compares two arms whose work has never been costed
  - An answer set is validated by models rather than by people
tags:
  - evaluation
  - corpus
  - gold-answers
  - metrics
  - validation
---

# Build the measurement instrument before the retrieval machinery

## Context

A retrieval benchmark has three separable parts: the documents, the questions with their gold
answers, and the machinery that answers them. The instinct is to build the machinery first and
label data afterwards, because labels feel dependent on what the retriever does. They are not. A
retriever can change its scores, its candidate set and its result order without moving a single
gold answer, so the data side can freeze first and the runner can later be written against a
contract it did not invent.

`eval-corpus` took that route: two corpus buckets (`bucket-100`, `bucket-1k`), a 40-question
pilot, a validator and four metric formulas, with no runner, no index and no `crates/` change.
The practices below are what made the resulting instrument trustworthy; each one removes a way
for the benchmark to pass while measuring nothing.

## Guidance

### Gold answers come only from real documents

Derived documents exist to add scale and plausible near-misses, never answers. A gold answer must
name a document that a person could open at the pinned commit; anything generated from the corpus
is a distractor. Otherwise a question and its "answer" can both descend from the same synthesis
step, and the benchmark measures the generator's agreement with itself.

Make the separation structural instead of checking it afterwards. In `tooling/eval/` the derived
documents live in their own collection `derived`, at `d-NNNN` entry ids, outside the real
collection set (`specs`, `knowledge`, `adr`, `docs`). A derived `document_ref` therefore cannot
equal a real one by construction, before any validation runs. Keep two independent barriers on
the answer key: the generation rule forbids reading derived documents, and the validator rejects
any answer that resolves to one.

### A section's identity is its shipped id, not its heading text

Headings get renamed; section ids survive a rename. Gold data is written by a person reading a
page, so it naturally stores heading text — but measurement must compare the id the read path
returns. Do the resolution once, before any metric:

- Each gold heading must match exactly one heading in the primary answer document.
- That heading's section id is the gold id.
- A heading that matches no section, or more than one, invalidates the question and removes it
  from the measured set. It is not scored as a miss, because the miss would be an artefact of the
  label, not of the retriever.

Compare `(document_ref, section_id)` pairs as sets on both sides. Set membership caps a
per-question term at 1 even when a returned list names one section twice or two gold headings
resolve to the same id; a list-based count can exceed 100% and hides duplicate hits.

### One cost span per question per arm

Cost is per question, not per run, and both arms measure in the same run on the same bucket. The
span opens before the question's first read operation and closes after its last. Everything the
question performs belongs inside it: listing, scoring, merging, hydration and matching. Per-bucket
setup such as creating and filling baseline stores lies outside every span; otherwise one arm
amortises setup over the question and reports work it did not do.

Sum `tokens` and `tool_calls` over the operations inside the span, and take `wall_ms` from the
span itself. Gate each component separately. A single blended "cost" number lets an arm buy one
component with another, and a partial span silently reports less work than the arm performed.

### Size buckets by role, not by convenience

A small bucket built from one repository's agent corpus is a smoke test: it proves the build and
the schema, and it carries no question set, so it can never be a gate input. Gates run on the
bucket that has audited questions across all source repositories. Write the roles into the
contract, not into habit — a gate that quietly reads the smoke bucket is indistinguishable from a
passing gate.

### Make illegal states structural where possible, and refuse ambiguity loudly

- A manifest entry is legal only when collection `derived` holds exactly the `kind: derived`
  entries. A `real` entry under `derived` is a malformed manifest and exits 2; it is not a
  question defect. Treating it as a bad question lets the validator keep running against a
  corpus whose answer key is already unsound.
- Refuse symbolic links when resolving a source document or a bucket path. A link can point
  outside the source tree, so hashing "through" it either records the wrong bytes or writes
  outside the output root. A symlinked document is a build error, never a silent copy.
- A rebuild drifts only by content: pin the source repository commit and each document's SHA-256
  digest, and let a rebuild comparison read commit and digest rather than the remote URL string.

### Record what kind of audit actually happened

Three independent LLM judges with a majority vote is a model audit. Cross-review by models does
catch echoed paths and under-specified scenarios, so it is worth recording in detail — seats,
report paths, per-question verdicts, majority dispositions, re-audits of changed questions — but
it is not a human audit. Keep the question lines at `audited: false` with no human audit object,
report model-audited counts separately, and defer usability judgement to a human sample of the
full set. A pilot's numbers are schema and process evidence; 40 questions cannot carry a
recall gate.

### Freeze the contract on data shapes and formulas

The contract can freeze before the runner exists because it names only data: documents and their
refs, the question fields, how a gold heading resolves to a section id, where a cost span starts
and ends, and the formulas with their gates. It names no search signature, score, candidate set
or ordering. That boundary is what lets the instrument land while the retrieval machinery is
still undecided, and it is also why a later `document_ref` change moves only the schema version
and one question field shape, not the corpus, the derivation rule or the formulas.

## What not to do

- **Write questions from the derived documents.** The answer set then depends on the same
  synthesis that produced the distractors, and the benchmark grades its own generator.
- **Compare heading text to heading text.** A renamed heading turns a correct hit into a miss, and
  a duplicate heading turns one answer into two. Resolve to ids first.
- **Measure a span that starts after the first read or ends before hydration.** Both shortcuts
  report a smaller cost than the arm really paid, and the gate becomes a measure of what was
  instrumented rather than what was done.
- **Point the gate at the smoke bucket.** A bucket without an audited question set can only
  confirm that files build.
- **Call a three-judge model review a human audit, or let its numbers become gate input.** Keep
  the two records apart; a report that mixes them overstates what was verified.
- **Treat a malformed manifest as a question failure.** It exits 2 and stops the measurement; a
  validator that keeps voting on questions cannot repair an unsound corpus.
- **Let a symlinked source through.** The digest then attests to bytes that are not in the pinned
  tree, and drift checking compares against the wrong document.

## Verification

A later runner can rely on the following; the last item is a duty it must perform itself:

- Rebuilding a bucket from the pinned commits reproduces byte-identical manifests and trees, and
  the drift check exits 1 listing every document whose bytes, set or `document_ref` changed.
- `node tooling/eval/validate-questions.mjs --questions tooling/eval/fixtures/pilot-40.jsonl
  --bucket <bucket-dir>` exits 0 on a clean question set, 1 on any violation (reporting all of
  them, not the first), and 2 on a usage error or an unreadable input.
- Every gold answer resolves to a real document in the bucket's manifest; `ANSWER_NOT_IN_BUCKET`
  and `ANSWER_IS_DERIVED` enforce that and nothing else. Heading→section-id resolution is not
  checked by any shipped tool: the runner must resolve each gold heading to exactly one section
  id in the primary answer document before it measures anything, and invalidate a question whose
  heading matches zero or two sections.
- The four metric formulas read only `document_ref`, section id and the per-question cost triple,
  so any read path that exposes those three shapes can be measured without re-freezing the
  contract.
