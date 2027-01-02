# ADR: Add a first-class zero-network `Judge` capability compatible with System One decision models

Status: implemented — Wave 1 specification, core implementation, and Wave 2 calibration harness are implemented; `judge: None` remains the opt-in default until live close-call evaluation clears the `L0` Owner-agreement gate
Date: 2027-01-02

## Problem

MindCore hosts that already operate fast, calibrated, typed probability decision models (such as
System One / Jev-compatible backends or self-hosted equivalents) currently have only `Embedder` and
`Reasoner` seams in `crates/mindcore-spi`. Routing every classification or gating decision through
`Reasoner` forces hosts to pay general-reasoning latency, token cost, and brittle JSON-prose parsing
for routine write-side judgments (GitHub issue `#53` / local `I-000142`).

At the same time, every existing `Reasoner` callsite couples closed-schema classification with
free-text or span generation (`rationale`, `reason`, `fragment`, `canonical_name`, verbatim
`anchors`, `CognitionRecord`). Treating a decision model as a drop-in alias for `Reasoner` fails
because System One models do not generate text, and naive scalar `confidence < T` gating fails on
`Noul` (which has no `confidence` field), `Choice` (whose `confidence` linearly rescales `p_max`
per option count), and `Score` (whose expected value hides bimodal splits).

Without an explicit architecture decision, four regressions risk creeping in:

1. Vendor HTTP/TLS clients leaking into zero-network core crates (`P4`).
2. `Judge` failures or malformed probability outputs silently coercing to `"no"` or `drop` (`P2`).
3. `Judge` calls entering read/frame-assembly paths (`P3`).
4. Ad-hoc capability setters diverging from `Embedder` / `Reasoner`, or uncalibrated autonomy
   shipping enabled by default (`autonomy.md` `L0`).

## Decision

Adopt the staged architecture recorded in Owner rulings `OD-001` through `OD-007` (see
[`.agents/decisions/precedents/2027-01-02-judge-role-system-one-and-cascade.md`](../../../decisions/precedents/2027-01-02-judge-role-system-one-and-cascade.md))
and specified in
[`.agents/specs/architecture/judge-capability.md`](../../../specs/architecture/judge-capability.md):

1. **Staged delivery (`OD-001`).** Batch 1 delivers the architecture spec, this ADR, the Decision OS
   precedent, offline calibration fixture data (`fixtures/judge-eval/`), the zero-network
   `mindcore-spi::judge` contract + `SystemOneJsonJudge<F>` bridge, first-class capability wiring,
   hybrid write-workflow judgment legs, `P3` read-purity checks, and a runnable documented example.
   Batch 2 (optional, gated after Batch 1) adds an outer HTTP adapter crate mirroring
   `crates/mindcore-embed`, additive `mindcore-nshm` integration (`set_judge(...)` + pull-bridge),
   `mindcore-cli`/MCP surfaces, and bilingual user documentation.
2. **First-class capability & `0.x` minor SemVer bump (`OD-002`).** Add
   `judge: Option<&'a dyn Judge>` to `MindCapabilities<'a>`, `judge: Option<Arc<dyn Judge>>` to
   `MindProviders`, and `JudgeUnavailable`, `JudgeFailed`, and `InvalidJudgeOutput` variants to
   `SpiError` (with exhaustive `workflow_reject` mapping). Source inspection confirms that
   `MindCapabilities<'a>`, `MindProviders`, and `SpiError` are currently exhaustive (not
   `#[non_exhaustive]`), whereas `CognitiveTaskKind`, `SettlementDraft<'a>`, and
   `ProposalDraft<'a>` already carry `#[non_exhaustive]` (correcting earlier prose drift). Per
   [`docs/semver.md`](../../../../docs/semver.md), this constitutes a breaking `0.x` minor bump
   cut strictly by dispatching `.github/workflows/new-release.yml` — feature PRs never bump
   `Cargo.toml` manually. The minor bump also evaluates adding `#[non_exhaustive]` to
   `MindCapabilities<'a>`, `MindProviders`, and `SpiError` to prevent future additive breakage. On
   `mindcore-nshm`, `set_judge(...)` is added without changing `set_providers` arity.
3. **Hybrid write-workflow legs & strict `P3` purity (`OD-003`).** Split qualified write workflows
   into atomic judgment legs (`Judge` + Rust truth table) and generation legs (`Reasoner`):
   `absorb`/`absorb_pending` action gating (excluding `fragment` and rewriting `update`),
   `consolidate` cluster pre-gate, `ingest` review `accept`/`reject`, and `ingest` `Access`
   pre-classification using four substantive options (`experienced`, `learned`, `receipt`,
   `own_record`) paired with companion `Noul` `any_access_fits` (plus reserved
   `CognitiveTaskKind::Rerank` for future explicit non-default use). `recall`, `recall_context`,
   `search`, `assemble_mind_frame`, and `cognition_read` remain strictly zero-`Judge`.
4. **Probability-band truth table, `max` safety cascade, and safe judge-only mode (`OD-004`).**
   Reject scalar `confidence < T` gating. Use `Noul` 3-band routing (`< 0.3` / `[0.3, 0.7]` /
   `> 0.7` initial bounds), `Choice` `p_max` + `p_max / p_second` margin + companion null-`Noul`,
   `Score` full-distribution bimodal and tail-mass checks, and `max`-style redline escalation.
   Treat all transport/auth/rate-limit/parse/validation errors as typed `SpiError` or explicit
   `escalate` (`error != "no"`). Under `(Some(Judge), None)`, execute only deterministic
   non-generative verdicts and return `ReasonerUnavailable` or hold `Pending` for generative or
   uncertain legs. Under `(None, Some(Reasoner))`, run the unmodified legacy path.
5. **Typed three-layer `JudgeCriteria` & zero-migration provenance (`OD-005`).** Separate
   structured `state`/`questions`/`criteria` into Layer 1 immutable schema/companion-`Noul`/redlines,
   Layer 2 built-in `mindcore.*` rubrics, and Layer 3 `DomainLens`/host additive redlines with
   fail-closed validation. Persist resolved `model`, criteria digest, token `usage`, client-measured
   latency, and routing/escalation diagnostics inside existing `memory_journal` decision markers
   and `extensions_json` — zero SQLite migration.
6. **Zero-network core bridge & `L0` calibration gate (`OD-006`).** Batch 1 ships only the
   zero-network `Judge` trait, strict validator, `SystemOneJsonJudge<F>` closure bridge, and a
   runnable example. `judge: None` stays the opt-in default until real close-call evaluation against
   Owner rulings measures `>= 85%` agreement ([`.agents/decisions/autonomy.md`](../../../decisions/autonomy.md)).

## Alternatives considered

- **Wrap System One behind `Reasoner` / `PromptReasoner`.** Avoids a new role in
  `MindCapabilities<'a>`. Rejected: System One models cannot generate free-text rationales,
  rewrites, extracted claims, verbatim anchors, or cognition records, and `Reasoner`'s JSON-text
  interface drops native batched probability distributions and companion-`Noul` semantics.
- **Additive-setter-only shim (`Mind::with_judge(...)` without touching `MindCapabilities<'a>` or
  `SpiError`).** Avoids a `0.x` minor SemVer bump. Rejected: splits provider injection between
  first-class capabilities (`embedder`, `reasoner`) and an out-of-band setter, obscures `Judge`
  errors by folding them into unrelated `SpiError` variants, and complicates parity across
  `MindWorkflows` implementors.
- **Add an append-only SQLite migration for Judge audit columns/tables.** Gives dedicated relational
  columns for probability vectors and resolved model IDs. Rejected: introduces an `L0` schema
  migration (`docs/storage-compatibility.md`, `tooling/migrations/migrations.lock.json`) and `.sqlx`
  churn when existing `memory_journal` decision markers and `extensions_json` already carry typed
  audit metadata without altering storage shape.
- **Scalar `confidence < T` escalation threshold.** Simpler single knob. Rejected: mathematically
  invalid across primitives (`Noul` lacks `confidence`, `Choice` `confidence` shifts meaning with
  option count `n`, and `Score` expected value conceals bimodal splits and boundary-crossing mass).
- **Accelerator-only `(Some(Judge), None)` returning `ReasonerUnavailable` for every call.**
  Minimizes new autonomous semantics when no `Reasoner` is installed. Rejected in favor of safe
  judge-only execution for deterministic, non-generative, high-certainty judgments (`promote`
  verbatim, template-reason `drop`, `escalate`, `no_change`, `accept`/`reject`, `Access::None`)
  while still failing closed with `ReasonerUnavailable` / `Pending` for anything generative or
  uncertain.
- **Bundle an HTTP System One client crate in Batch 1 (or permanently exclude one).** Batch 1 HTTP
  bundling expands release/SemVer cohort surface (`tooling/semver/check.mjs`,
  `.github/workflows/release.yml`) before calibration proves value; permanent exclusion forces every
  host to rewrite retry/auth boilerplate. Deferred cleanly to optional Batch 2.
- **Allow `Judge` on default read paths (`recall` / `assemble_mind_frame`).** Enables online
  reranking. Rejected: violates `P3` read purity and deterministic frame assembly.

## Consequences / Acceptance Status

- `.agents/specs/architecture/judge-capability.md` defines the System One contract, 2×2 matrix,
  qualified decision-point table, escalation/error rules, typed three-layer `JudgeCriteria`,
  anti-echo `state` partitioning, zero-migration provenance, `P1`–`P6` checklist, and `L0` `>= 85%`
  gate, and passes `mstar-harness lint`.
- `fixtures/judge-eval/stream-v1.json` and `fixtures/judge-eval/README.md` capture deterministic
  offline calibration and safety cases across all required primitive, permutation, bimodal, redline,
  error, and capability-mode classes.
- `crates/mindcore-spi/src/judge.rs` provides zero-network DTOs, `validate_judge_response`, `Judge`,
  `SystemOneJsonJudge<F>`, three-layer `JudgeCriteria`, and truth-table evaluation; `cargo tree`
  confirms zero HTTP/TLS/network dependencies in core crates.
- `MindCapabilities<'a>`, `MindProviders`, and `SpiError` carry first-class `Judge` wiring without
  manual `Cargo.toml` version bumps; `judge: None` leaves all existing workflow tests passing
  unmodified.
- Qualified write workflows route judgment legs to `Judge`, fall back/escalate cleanly, record
  zero-migration provenance, and counting-stub tests prove zero `Judge` calls on `P3` read paths.
- A runnable documented example (`crates/mindcore-runtime/examples/custom_judge.rs`) passes a
  `SystemOneJsonJudge` into `Mind` and serves a judgment decision plus escalation handling.
- The consumer calibration and safety harness (`crates/mindcore-consumer-tests/tests/judge_capability.rs`)
  exercises `fixtures/judge-eval/stream-v1.json`, `fixtures/promotion-eval/stream-v1.json`, the
  full `2×2` capability matrix, frozen-space/authorization guards, `DomainLens`/`WriteLint`/CAS
  checks, `archived`/`fenced` legacy parity, active-space `ingest` Reviewer receipts, and `P3`
  read-purity counting stubs.
- Before promoting from opt-in `judge: None` to any default autonomous role, a real close-call
  evaluation against Owner rulings achieves `>= 85%` agreement alongside the guardrail bounds in
  the precedent.

## Risks

- **Mechanical migration across exhaustive `MindCapabilities<'a>` struct literals and `SpiError`
  matches.** Mitigation: compiler-checked updates across workspace callsites with zero behavioral
  changes on `judge: None`; release versioning handled solely via `.github/workflows/new-release.yml`.
- **Unknown real-stream calibration and cost/latency ratio.** Mitigation: keep `judge: None` as
  opt-in default until an Owner-authorized close-call evaluation passes `>= 85%` agreement; enforce
  kill criteria (`< 40%` offload narrows scope; `> 5%` false drop/update tightens escalation bands).
- **Model jaggedness (option-order bias, literal reading, date/math weakness, prompt injection).**
  Mitigation: partition `state`, run date/math/counts in Rust, test option-order permutations in
  `fixtures/judge-eval/stream-v1.json`, apply `max`-rule injection/safety redlines, and preserve
  `WriteLint`, CAS, `DomainLens::validate_proposal`, and `PolicyHook`.
- **Backend alias drift invalidating calibration.** Mitigation: record the resolved versioned
  `JudgeResponse::model` ID in provenance and recommend pinning versioned model IDs in production.
- **Unmodified `Cargo.toml` workspace version vs breaking `0.x` change in `main` before release.**
  Mitigation: release cuts go through `.github/workflows/new-release.yml` selecting a `0.x` minor
  bump per `docs/semver.md`; `node tooling/semver/check.mjs --static` validates coherence.
