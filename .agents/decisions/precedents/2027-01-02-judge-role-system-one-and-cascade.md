---
status: active
principles:
  - P1
  - P2
  - P3
  - P4
  - P5
  - P6
subsystems:
  - "SPI / Workflows"
  - "Runtime / Facade"
  - "CLI / MCP"
  - "Native Shell (NSHM)"
reconsider_trigger: "Calibrated close-call evaluation shows < 85% Owner agreement (keeps judge: None opt-in under autonomy.md L0), < 40% Reasoner offload rate, or > 5% novel false drop/destructive update rate without escalate"
source_type: owner-decision
sync_commit: "8456f93ceb19d414c2a23704b5280be50ab3b2f1"
covered_paths:
  - "CONCEPTS.md"
  - "docs/semver.md"
  - "docs/storage-compatibility.md"
---

# Judge Role, System One Contract & Cascade Boundary

## Context

MindCore hosts integrating calibrated, typed probability decision models (System One / Jev-compatible
backends) need a first-class `Judge` role separate from `Reasoner` and `Embedder` (GitHub issue
`#53` / local `I-000142`). These Owner-confirmed rulings (`OD-001` through `OD-007`) establish the
staged scope, API/SemVer path, read/write boundary, escalation truth table, typed criteria layering,
zero-migration provenance, and calibration gate governing `Judge`.

They extend rather than replace
[`2026-12-31-autonomous-memory-promotion-and-modular-prompts.md`](2026-12-31-autonomous-memory-promotion-and-modular-prompts.md).

## Owner-Confirmed Rulings

- **`OD-001` (`scope-approach`: `delusional-staged`)**: Deliver in staged batches. Batch 1 lands
  the architecture spec, proposed ADR, this precedent, zero-network `mindcore-spi` `Judge` contract
  and `SystemOneJsonJudge` JSON closure bridge, Runtime cascade and runnable example, and offline
  calibration evaluation fixtures/harness. Batch 2 optionally adds an outer HTTP adapter crate
  (mirroring `crates/mindcore-embed`), `mindcore-nshm`, and `mindcore-cli`/MCP surfaces.
- **`OD-002` (`capabilities-semver-and-surface`: `minor-bump-first-class`)**: Expose `Judge` as a
  first-class capability on `MindCapabilities<'a>`, `MindProviders`, and `SpiError` (a breaking
  `0.x` minor change per `docs/semver.md`, cut strictly via `.github/workflows/new-release.yml`;
  feature PRs never bump `Cargo.toml` manually). Evaluate adding `#[non_exhaustive]` on those types
  during the minor bump. Keep `mindcore-nshm` additive via `set_judge(...)` without changing
  `set_providers` arity.
- **`OD-003` (`qualifying-decision-points-and-read-boundary`: `write-workflows-hybrid-plus-p3-pure`)**:
  Route write-side/workflow judgment legs to `Judge` when supplied while keeping generative legs on
  `Reasoner` (`absorb`/`absorb_pending` action gating excluding `fragment` and rewriting `update`;
  `ingest` `accept`/`reject` review leaving `revise` on `Reasoner`; `ingest` `Access` 5-way
  pre-classification; `consolidate` cluster value pre-gate; reserved `CognitiveTaskKind::Rerank` for
  future explicit non-default use). Keep `P3` read paths (`recall`, `recall_context`, `search`,
  `assemble_mind_frame`, `cognition_read`) strictly zero-`Judge`.
- **`OD-004` (`escalation-and-judge-only-policy`: `probability-band-truth-table-plus-safe-judge-only`)**:
  Escalate via probability bands, margins, distribution checks, and a Rust truth table with
  `max`-rule safety cascades (`Noul` three-band initial bounds `0.3` / `0.7`; `Choice` `p_max` +
  `p_max / p_second` + companion null-`Noul`; `Score` full-distribution bimodal and boundary tail
  mass; any fired safety redline `Noul` escalates). Never use scalar `confidence < T` alone. API,
  auth, rate-limit, timeout, and parse/validation failures return typed errors or explicit `escalate`
  and never coerce to `"no"` or `drop`. Under `(Some(Judge), None)`, execute only deterministic
  non-generative judgments and return `ReasonerUnavailable` or hold `Pending` for generative or
  uncertain legs.
- **`OD-005` (`criteria-layering-and-provenance-storage`: `typed-criteria-layers-zero-migration`)**:
  Define a typed three-layer `JudgeCriteria` contract aligned with `OD-005` modular prompts:
  Layer 1 immutable question schema, option vocabulary, companion-`Noul` invariants, and safety
  redlines; Layer 2 built-in `mindcore.*` structured criteria modules; Layer 3 `DomainLens`/host
  additive redlines with fail-closed validation (cannot override or weaken Layer 1). Record `Judge`
  provenance (resolved versioned `model`, criteria digest, token `usage`, client-measured latency,
  probability/band summary, and escalation reason) inside existing `memory_journal` decision
  markers and `extensions_json` with zero SQLite migrations.
- **`OD-006` (`adapter-packaging-and-calibration-gate`: `zero-net-bridge-first-and-85pct-gate`)**:
  Batch 1 ships only the zero-network `Judge` trait, `SystemOneJsonJudge` closure bridge, and
  runnable example (hosts supply HTTP/local/mock transport). Optional outer HTTP crate packaging
  waits for Batch 2. Keep `judge: None` as the opt-in default until a calibrated close-call
  evaluation measures `>= 85%` agreement against Owner rulings (`autonomy.md` `L0`).
- **`OD-007` (`approve`: `approve`)**: Owner approved the Judge System One Goal Contract (`r1`),
  authorizing Wave 1 specification and core implementation under the guardrails above.

## Boundary & Counter-Examples

- **Must hold**: Live ACL, grant, subject-fence, and space-freeze checks run before invoking `Judge`
  and re-check inside the write transaction (`P1`). `Judge` never writes storage; drafts pass
  `WriteLint`, typed provenance, CAS citation validation, `DomainLens::validate_proposal`,
  `PolicyHook`, and idempotent receipts (`P2`). Core crates remain zero-network (`P4`).
  `judge: None` preserves legacy `Reasoner` behavior with unmodified workflow tests passing (`P5`).
- **Counter-example — coercing failure to `"no"`**: Treating a `429`, `529`, `401`, timeout,
  malformed JSON, or `NaN` probability as `noul = 0.0`, `drop`, or `no_change`.
- **Counter-example — scalar confidence gate**: Routing `Choice` or bimodal `Score` answers with a
  single `confidence < T` check, ignoring companion `Noul`, option count `n`, runner-up margin, or
  bimodal probability mass.
- **Counter-example — `Judge` on reads**: Invoking `Judge` inside `recall`, `recall_context`,
  `search`, `assemble_mind_frame`, or `cognition_read`.
- **Counter-example — network client in core**: Adding HTTP or TLS client crates to
  `mindcore-spi`, `mindcore-runtime`, `mindcore-nshm`, or default `mindcore-cli`.
- **Counter-example — bypassing calibration gate**: Enabling `Judge` as a default unattended
  autonomy path before measuring `>= 85%` close-call agreement against Owner rulings.
- **Counter-example — manual version bump**: Editing workspace version in `Cargo.toml` inside a
  feature PR instead of cutting the `0.x` minor release through `.github/workflows/new-release.yml`.
