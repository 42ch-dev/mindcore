# ADR: The router model is selected and benchmarked by one independent programme — a general-model probe first, an in-house or a released benchmark, the deterministic baseline and the rendering lift, and stay-general, train or drop decided on the evidence
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-02
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-action-oriented-evidence-rendering.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-write-path-delta-sensor.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-host-profile-contract.md`

## Problem

Both inputs bind the router's model choice to one external yardstick. Input A mounts a cheap general model with structured output as its own Step 0, then sets release gates on `MemReal-Bench` — a format rate, an SMR floor, a held-out-domain F1, a cross-generator drop, an abstention F1 and a latency ceiling — and schedules a trained model behind them. Input B adopts the same benchmark with four arms — a deterministic frame, a general model as router, an adaptive dual-speed trained router, and the published system — and four metrics, and places the router last, on the recall-miss gap its rendering baseline exposes.

As of 2026-12-02 that benchmark is `[UNAVAILABLE EXTERNAL]`: announced, not released — no code, no data, no licence. The paper's figures are `[VERIFIED EXTERNAL]` context. Three consequences follow. A programme whose only yardstick is unavailable has no measurement. A programme that fixes a trained model before a probe has run commits to a cost nothing has justified. And a programme that names a benchmark but not its sequence — baseline, rendering, router, dual-speed, trained model — lets each piece claim the others' evidence.

The corpus has rules the inputs do not know. The acceptance matrix gives every row one owner, one evidence class and one position; Track H never cross-substitutes; no post-gate row runs before the gate (`2026-12-02-consumption-acceptance-and-evaluation.md`). The router is in no Stage 1 arm (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`). The five-tier hard budget Input B's P0 is built on is rejected (`2026-12-02-hard-constraint-reserve-and-rule-overflow.md`), and the 1-hop walk it places first is rejected too (`2026-12-02-linked-evidence-hydration.md`). An ADR holds one decision among alternatives — never a training recipe, a dataset budget, a quantization target or a schedule. The previous record (`2026-12-02-router-benchmark-and-release-gate.md`, rejected) folded the benchmark into a gate-shaped instrument and left the model choice, the baseline and three of Input B's metrics without an owner.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/process/2026-12-02-router-model-selection-and-benchmark-program.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **`MemReal-Bench` as the yardstick now (both inputs).** Comparable to the paper. Rejected: unreleased and unlicensed as of 2026-12-02; nothing can measure on a benchmark nobody can run.
- **An in-house probe set as a temporary fallback until `MemReal-Bench` lands.** Less to build. Rejected: a fallback borrows its definitions from the thing it waits for and inherits that thing's unavailability; the in-house benchmark is the mechanism, with its own pre-registration, real-source gold answers, human audit and source-user separation, and the published benchmark is an addition behind preconditions, never the thing the programme waits on.
- **Keep the benchmark as a gate-shaped instrument apart from model selection (the previous record).** One instrument. Rejected: the owner made the programme independent — a yardstick that does not own the baseline, the base-model choice and the sequence lets each piece claim the others' evidence; `2026-12-02-router-benchmark-and-release-gate.md` is rejected and this record replaces it.
- **`MemReal-Bench` as a Stage 1 gate.** One benchmark. Rejected: Stage 1 is the four-arm `H-Factory` benchmark; a dialogue-memory benchmark is a different surface and regime, and the router is in no arm.
- **Run the published system as a baseline arm (Input B).** Direct comparison. Rejected: its code is unreleased; a comparison against reported figures is not a measurement.
- **Adopt Input A's release gates as product acceptance.** Ready-made thresholds. Rejected: a model's release criteria are the training track's; product acceptance is the provider's increment, its safety and its degrade contract.
- **Adopt Input B's "match or beat the published figure".** Ambitious. Rejected: an unverifiable comparison on an unavailable benchmark.
- **Adopt Input A's base-model names and latency figures.** A ready choice. Rejected: a base model is selected by a recorded comparison on the pre-registered probe set; a named model and a latency figure adopted before that comparison are the training track's, not the corpus's.
- **Put the router in a Stage 1 arm.** Measured with the kernel. Rejected: it thickens the layer under test; Stage 1 measures the five invariants and nothing else.
- **Commit to a trained router now (Input A's plan).** Ahead of the evidence. Rejected: before the probe, nothing shows a router helps at all, let alone a trained one.
- **Skip the general-model probe and train directly.** Faster to the target. Rejected: the probe is the cheapest falsification, and a trained model without it is a cost nothing justified.
- **Defer the instrument until the router exists.** Design later. Rejected: the pre-registration precedes the build — a threshold chosen after a result is tuned to it, the recorded failure Stage 1 exists to prevent.
- **Adopt Input A's latency targets or Input B's range as the row's bound.** One of the two. Rejected: neither; the bound is pre-registered on the deployment's hardware and the measured figure is reported against it.
- **Leave the Recall-Miss vs Realization-Failure split, the Know→Use Gap and the token bill for the pre-registration to define.** Less text. Rejected: the split is the one metric that chooses between router and rendering investment, and the other two are the cost and the knowing-using distance the inputs name; a row deferred to a pre-registration has no owner, and the matrix gives every row one.
- **Adopt Input B's P0 as a gate, or its five-tier hard budget as the budget.** Prioritized by the input. Rejected: P0 is historical prioritization input; the five-tier form is rejected in the hard-constraint record and stays rejected, and no gate is created from a priority order.
- **Forbid `H-Narrative` adoption outright.** Strictest. Rejected: Stage 2B is the Narrative surface's own transfer test and a dialogue-memory metric is exactly what it may freeze; the rule it needs is against Stage 1 and the other slices, not against its own definition.

## Acceptance criteria

- The programme's pre-registration exists, hashed, before any router build: arms, probe source and its licence, generator, every arm's `RouterIdentity`, budgets, thresholds, minimum sample.
- The in-house probe set is frozen with real-source gold answers, a recorded human audit of a named sample — a model audit does not count — and a recorded source-user separation; no probe asks a question its own source has answered.
- The rows owned by this record — `Router benchmark pre-registration`, `M0 baseline and rendering lift`, `Router ablation`, `Router latency`, `Abstention`, `SMR (standalone probe)`, `Recall-Miss vs Realization-Failure split`, `Know→Use Gap` and `Token bill per 1,000 turns` — appear in the acceptance matrix `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at post-gate, each with one class and one position. Rows owned by other records that the same run reports are not this record's: `Trigger rate and fast-path share` (dual-speed record), `Kernel never renders` and `Rendering layout` (rendering record), `Hard-part parity` and `Zero router calls, by construction and on overflow` (router capability record), and the Stage 2B adoption of SMR as `H-Narrative` (the transfer record's `H-Narrative` row).
- The base-model selection and the trained-model decision are each a dated corpus action on this record taken after the general-model probe's result, naming the evidence; no trained-router arm exists before the trained-model decision.

## Risks

- **An in-house benchmark is costly to build and not comparable with the paper's figures.** Stated: comparability is renounced; the probe set's own pre-registered definitions are the measurement, and its gold answers are real-sourced and human-audited so the cost buys a measurement rather than a label.
- **Source-user separation shrinks the usable probe set.** Kept: a probe that tests a user on a source that user supplied measures recall of a leak, not of memory; a smaller clean set is worth more than a larger contaminated one.
- **The router may show no increment.** Kept: that is the probe's job; the cheapest falsification comes first, and the three-way decision allows drop.
- **The licence, when it appears, may forbid training use.** Stated: evaluation and training rights are separate preconditions; a training decision waits on the second.
- **The three-way decision is contested after the fact.** Mitigation: it is a dated corpus action naming the probe's evidence; a re-opened decision is a new corpus action, not an argument.
- **Under Branch A the programme never runs.** Kept: that is the gate's purpose.
