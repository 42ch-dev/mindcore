---
kind: "goals"
sync_commit: "cf803251280a19b648968966e308cb8478e2ba5a"
covered_paths:
  - "README.md"
  - "CONCEPTS.md"
---

# Project Goals & Guardrails

## Overall Mission

Provide a local-first, tenant-isolated, deterministic cognitive core for AI agents—enforcing live ACL admission, a single audited write boundary, pure read/frame assembly, and consumer-neutral extensibility while supporting bounded autonomous memory promotion when an external `Reasoner` and `Embedder` are attached.

## Subsystem Goals & Guardrails

| Subsystem | Status | Goal | Baseline -> Target | Guardrail / Signal | Gate / Eval Pointer |
| --- | --- | --- | --- | --- | --- |
| Storage / SQLite | baseline | Append-only migrations and single-transaction durability for memory, citations, and embeddings. | Schema compatibility checks active -> keep zero destructive migrations and pure-SQLite settlement. | Zero schema drift; idempotent receipts and honest `OUTCOME_UNCERTAIN` handling. | `docs/storage-compatibility.md`; workspace storage tests in `crates/`. |
| SPI / Workflows | tracking | Capability-graded autonomous settlement with layered modular Reasoner prompts (`mindcore-memory-promote-v1`) and explicit `HumanReviewPolicy` opt-in. | Real-stream `autonomous_settlement_rate` baseline: `unknown` (default lexical `absorb` without a bound `Reasoner` holds all `Pending`) -> target `>= 90-95%` routine settlement, `<= 10%` escalation. | `>= 50%` pollution reduction vs blind auto-promote; `>= 30%` paraphrase-duplicate detection gain vs lexical `absorb`; `<= 5%` false drop/destructive update without `escalate`. | Shipped deterministic synthetic eval fixtures and tests: `fixtures/promotion-eval/`, `fixtures/consolidation-eval/`, `crates/mindcore-consumer-tests/tests/{autonomous_memory_promotion,cross_layer_consolidation}.rs` (including the independent `contradiction_ambiguous` safety gate; real-stream baseline remains `unknown`). |
| Runtime / Facade | baseline | Pure, deterministic frame assembly and unified `absorb` / `absorb_pending` autonomous intake alongside stage-only `capture`. | Zero-mutation reads enforced -> preserve read purity while keeping `PolicyHook` boilerplate at zero lines for default auto mode. | Zero LLM calls or mutations on `recall`, `recall_context`, `search`, `assemble_mind_frame`, `cognition_read`. | `CONCEPTS.md`; consumer and facade contract tests in `crates/`. |
| CLI / MCP | baseline | Safe, scriptable, least-privilege tenant access matching the embedded binary contract (`mindcore --skill`). | Admin writes gated behind `--allow-admin-writes` -> maintain parity across CLI flags, exit codes, and MCP tool envelopes. | Explicit JSON error envelopes; zero silent privilege escalation. | `crates/mindcore-cli/SKILL.md`; `docs/cli-mcp.md`. |
| Native Shell (NSHM) | baseline | Faithful host binding parity for native JS/TS consumers embedding MindCore. | Consumer fixtures and feature-gated deliberation checks active -> preserve API/wire parity with core runtime semantics. | Zero divergent policy defaults or ACL bypasses relative to Rust facade. | `fixtures/native-shell-consumer`; NSHM CI checks in `.github/workflows/ci.yml`. |
| Mind Viewer | baseline | Accessible, single-light-theme inspection UI enforcing repository design-system boundaries. | Import boundary check (`tooling/ci/viewer-imports.mjs`) active -> maintain Tier-compliant token usage and zero cross-boundary leaks. | Single light theme preserved; zero unauthorized package or layer imports. | `apps/mind-viewer/DESIGN.md`; `bun tooling/ci/viewer-imports.mjs apps/mind-viewer`. |

## Cross-Cutting North Stars

1. **Zero-trust boundaries, zero-boilerplate defaults**: Live ACL, `WriteLint`, CAS, and idempotency stay mandatory even when autonomous promotion requires zero host `PolicyHook` code.
2. **Evidence over assumption**: Unmeasured baselines stay marked `unknown` until backed by reproducible fixtures or live telemetry; kill criteria trigger recalibration instead of silent shipping.
3. **Composable, neutral extensibility**: Built-in MindCore contracts stay consumer-neutral so integrators layer custom `DomainLens` and prompt modules without modifying core crates.
4. **Machine-owned truth**: Manifests, workflows, schemas, and eval fixtures own versions, compatibility, and thresholds—tracked prose points to them rather than copying them.
