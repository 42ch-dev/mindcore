# ADR: The router is measured by a new post-gate instrument — Zero-Mod versus Core plus router — that never substitutes for Stage 1 and waits on MemReal-Bench's release and licence

Status: rejected — replaced on 2026-12-02 by the independent programme record `2026-12-02-router-model-selection-and-benchmark-program.md`, which owns the general-model probe, the probe source, base-model selection and the benchmark mechanism this record folded into one gate-shaped instrument
Date: 2026-12-02
Scope: The router benchmark — its owner, class and gate position, its arms, its probe source and the release and licence preconditions on `MemReal-Bench`, the rows it reports, the substitution rules it adds, why model release gates stay outside product acceptance, and when a trained router is decided
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-action-oriented-evidence-rendering.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-stage-2-transfer-validation.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-host-profile-contract.md`

## Problem

Both inputs make one external benchmark the router's yardstick: `MemReal-Bench`, a dialogue-memory benchmark with a mental-state recall metric (SMR), reported by the paper both inputs draw on. Input B adopts it into the evaluation suite with four arms — a deterministic frame, a general model as router, an adaptive dual-speed trained router, and the published system as baseline — and four metrics. Input A sets release gates on it: a format rate, an SMR floor, a held-out-domain F1, a cross-generator drop, an abstention F1 and a latency ceiling.

As of 2026-12-02 that benchmark is `[UNAVAILABLE EXTERNAL]`: announced, not released — no code, no data, no licence, "planned upon acceptance". Its training and evaluation rights are unknown. The paper's figures are `[VERIFIED EXTERNAL]` context; its code is as unreleased as the benchmark.

The corpus has rules the inputs do not know. The acceptance matrix gives every row one owner, one evidence class and one gate position; Track H never cross-substitutes; S12's recall numbers are not the Stage 1 gate; none of the post-gate rows runs before the gate (`2026-12-02-consumption-acceptance-and-evaluation.md`). Stage 1 is a four-arm paired benchmark on the first consumer's surface with the router in no arm (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`). An ADR holds one decision among alternatives, never an acceptance checklist or an implementation plan. And the two inputs disagree on the SMR floor — one promises to match or beat the published figure, the other sets its floor below it — and on per-call latency, where one input's targets sit below the only published figure for the same model family.

## Proposal

**A new instrument with one owner, one class and one position.** A router benchmark, owned by this record, class `benchmark`, position **post-gate** as a standalone probe. Stage 2B may adopt SMR as its `H-Narrative` metric under its own frozen pre-registration, and that adoption is the transfer record's row, not this instrument's (`2026-12-02-stage-2-transfer-validation.md`). It is never Stage 1: it measures a different surface, a different regime and a component Stage 1 does not contain.

**Arms — `Zero-Mod Core` versus `Core + router`.** The arms differ only by the router: the same assets, the same generator, the same probe set, the same pre-registered budgets, and the same deterministic assembly substrate — so the hard part is the same bytes in both arms and only the soft selection differs. The first comparison is the **general-model probe** — a general model with structured output behind `ActiveRecallRouter` (`2026-12-02-active-recall-router-capability.md`), Input A's own Step 0 — run after the gate. A trained-router arm is added only if the trained-model decision below is taken. The inputs' published-system baseline arm is not run: its code is unreleased, and the paper's figures are context, never an arm.

**Probe source and preconditions.** Until `MemReal-Bench` is released, the instrument uses an **in-house SMR-style probe set** built under the existing evaluation contract: gold answers from real sources, and a model audit is not a human audit (`.agents/specs/testing/eval-contract.md`). `MemReal-Bench` may replace it only when three hold: it is released; its licence permits evaluation use — and, separately, any training use; and the probe source is named in the instrument's pre-registration. The Stage 2B freeze list may adopt the paper's SMR definitions only after the first two.

**Pre-registration precedes the build.** The instrument's arms, probe source, generator, every arm's `RouterIdentity`, budgets, thresholds and minimum sample are hashed before any router is built — the Stage 1 discipline, applied to a post-gate instrument.

**Rows — each one owner, class and position.** Router ablation: the net increment of `Core + router` over `Zero-Mod Core` on the surface, with no safety or false-block regression — the Track M rule, the gate on any default pack (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`). The trigger rate and fast-path share are reported from this run and are the dual-speed record's row (`2026-12-02-dual-speed-recall-orchestration.md`). Router latency: the median per triggered call, with assembly, route and generation broken out, reported against the pre-registered bound. Abstention: agreement with a labelled abstention set. SMR, as a standalone post-gate probe. Whether the rendering layout moves realization is the rendering record's row (`2026-12-02-action-oriented-evidence-rendering.md`). Two structural rows of the router capability record are asserted on every probe and are class `test`, not `benchmark`, and not this record's: hard-part parity — `RoutedPack`'s hard part byte-equal to `assemble_mind_frame`'s `M1` on every probe — and the overflow halt — with overflowing hard rules, zero router calls and a halted answer equal to the frame's (`2026-12-02-active-recall-router-capability.md`). Thresholds are the pre-registration's, not this record's.

**No substitution — with one adoption Stage 2B may make.** A router benchmark result is never Stage 1 evidence and never substitutes for `H-Factory` or `H-Game`; it never crowns universality, and Track U says nothing about the router. It is not `H-Narrative` evidence before Stage 2B runs. Stage 2B **may** adopt SMR as its `H-Narrative` metric — only inside that slice's own frozen pre-registration and only after the release and licence preconditions below, exactly as the slice adopts any `H-` definition (`2026-12-02-stage-2-transfer-validation.md`). The adoption is the slice's decision, recorded in its freeze list; a standalone post-gate probe's number is never read as the slice's result. This is added to the matrix's substitution rules.

**Model release gates stay outside product acceptance.** Input A's gates are a model's release criteria — the training track's, in its own repository. None is a product acceptance row. The product accepts a router provider by three things only: its measured increment on the surface, zero safety or false-block regression, and the explicit-degrade contract (`2026-12-02-active-recall-router-capability.md`). Where the inputs disagree — the SMR floor, the latency figures — this record adopts neither number: a product row reports measured figures against pre-registered bounds.

**A trained router is decided on evidence, after the probe.** Whether Mindcore commits to a trained router model is decided once the general-model probe has a result, among three alternatives: stay on the general model, train, or drop the router. The training handbook stays an external research input and is not ADR material; the only training-related decision this corpus holds is this one.

**Under Branch A** nothing here runs in the core; the router programme may continue as a consumer's vertical, outside the core decision.

## Alternatives considered

- **`MemReal-Bench` as the yardstick now (both inputs).** Comparable to the paper. Rejected: unreleased and unlicensed as of 2026-12-02; nothing can gate on a benchmark nobody can run.
- **`MemReal-Bench` as a Stage 1 gate.** One benchmark. Rejected: Stage 1 is the four-arm `H-Factory` benchmark; a dialogue-memory benchmark is a different surface and regime, and the router is in no arm.
- **Run the published system as a baseline arm (Input B).** Direct comparison. Rejected: its code is unreleased; a comparison against reported figures is not a measurement.
- **Adopt Input A's release gates as product acceptance.** Ready-made thresholds. Rejected: a model's release criteria are the training track's; product acceptance is the provider's increment, its safety and its degrade contract.
- **Adopt Input B's "match or beat the published figure".** Ambitious. Rejected: an unverifiable comparison on an unavailable benchmark.
- **Put the router in a Stage 1 arm.** Measured with the kernel. Rejected: it thickens the layer under test; Stage 1 measures the five invariants and nothing else.
- **Commit to a trained router now (Input A's plan).** Ahead of the evidence. Rejected: before the probe, nothing shows a router helps at all, let alone a trained one.
- **Defer the instrument until the router exists.** Design later. Rejected: the pre-registration precedes the build — a threshold chosen after a result is tuned to it, the recorded failure Stage 1 exists to prevent.
- **Adopt Input A's latency targets or Input B's range as the row's bound.** One of the two. Rejected: neither; the bound is pre-registered on the deployment's hardware and the measured figure is reported against it.
- **Forbid `H-Narrative` adoption outright.** Strictest. Rejected: Stage 2B is the Narrative surface's own transfer test and a dialogue-memory metric is exactly what it may freeze; the rule it needs is against Stage 1 and the other slices, not against its own definition.

## Acceptance criteria

- The instrument's pre-registration exists, hashed, before any router build: arms, probe source, generator, every arm's `RouterIdentity`, budgets, thresholds, minimum sample.
- The probe set is named with its licence; no run, record or freeze list cites `MemReal-Bench` before its release and licence are recorded as dated facts.
- The router is in no Stage 1 arm; no tracked text cites a router benchmark as a Stage 1 gate, as `H-Factory` or `H-Game` evidence, or as `H-Narrative` evidence before Stage 2B runs. Stage 2B adopts SMR as `H-Narrative` only inside its own hashed pre-registration and only after `MemReal-Bench`'s release and licence are recorded as dated facts; the adoption is cited from the slice's freeze list and never from a standalone probe run.
- The rows owned by this record — `Router benchmark pre-registration`, `Router ablation`, `Router latency`, `Abstention` and `SMR (standalone probe)` — appear in the acceptance matrix `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at post-gate, each with one class and one position. Rows owned by other records that the same run reports are not this record's: `Trigger rate and fast-path share` (dual-speed record), `Rendering layout` (rendering record), `Hard-part parity` and `Zero router calls, by construction and on overflow` (router capability record), and the Stage 2B adoption of SMR as `H-Narrative` (the transfer record's `H-Narrative` row).
- Every probe asserts the router capability record's `Hard-part parity` and `Zero router calls, by construction and on overflow` rows; a probe on which either fails is not a valid run.
- No model release threshold appears as a product acceptance row.
- The trained-model decision is a dated corpus action taken after the general-model probe's result, naming the evidence; no training recipe, data budget or schedule appears in any ADR body.
- Under Branch A no row runs in the core.

## Risks

- **An in-house probe set is costly to label and not comparable with the paper's figures.** Stated: comparability is renounced until the benchmark is released and licensed; the probe set's own pre-registered definitions are the measurement.
- **The router may show no increment.** Kept: that is the probe's job; the cheapest falsification comes first.
- **The licence, when it appears, may forbid training use.** Stated: evaluation and training rights are separate preconditions; a training decision waits on the second.
- **Under Branch A the instrument never runs.** Kept: that is the gate's purpose.
