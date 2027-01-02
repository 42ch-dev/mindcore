# Architecture: `Judge` Capability (System One / Jev-Compatible Decision Role)

## Scope

This specification defines MindCore's first-class `Judge` capability alongside `Embedder` and
`Reasoner` (tracking GitHub issue `#53` / local `I-000142`), aligned with Owner rulings `OD-001`
through `OD-007` in
[`.agents/decisions/precedents/2027-01-02-judge-role-system-one-and-cascade.md`](../../decisions/precedents/2027-01-02-judge-role-system-one-and-cascade.md)
and ADR
[`.agents/adr/implemented/architecture/2027-01-02-judge-role-system-one.md`](../../adr/implemented/architecture/2027-01-02-judge-role-system-one.md).

It specifies:

- The zero-network `Judge` trait, System One wire-mirror DTOs, strict validator, and
  `SystemOneJsonJudge<F>` closure bridge in `crates/mindcore-spi`.
- First-class capability injection in `MindCapabilities<'a>`, `MindProviders`, and `SpiError`.
- The complete `Judge × Reasoner` capability matrix and qualified decision-point table.
- Probability-band, margin, companion-Noul, bimodal-Score, and `max`-rule safety escalation
  semantics, including strict `error != "no"` failure behavior.
- The typed three-layer `JudgeCriteria` contract aligned with `OD-005` of
  [`2026-12-31-autonomous-memory-promotion-and-modular-prompts.md`](../../decisions/precedents/2026-12-31-autonomous-memory-promotion-and-modular-prompts.md).
- Partitioned `state` anti-echo rules, jaggedness mitigations, zero-migration provenance, `P1`–`P6`
  compliance checklist, and the `L0` calibration gate.

Authority for crate versions, workspace membership, SemVer rules, and migrations remains in the
owning machine manifests: [`Cargo.toml`](../../../Cargo.toml),
[`docs/semver.md`](../../../docs/semver.md),
[`docs/storage-compatibility.md`](../../../docs/storage-compatibility.md), and
`tooling/migrations/migrations.lock.json`.

### Non-goals

- **No network client in core crates.** `mindcore-base`, `mindcore-spi`, `mindcore-sqlite`,
  `mindcore-runtime`, `mindcore-nshm`, and default `mindcore-cli` remain free of HTTP, TLS, and
  network client dependencies (`P4`). Any HTTP adapter belongs either in the host closure or in a
  separate optional outer crate (mirroring `crates/mindcore-embed`).
- **No upstream `spoke-*` modification.** External `spoke-*` crates pinned in `Cargo.toml` remain
  unchanged.
- **No SQLite migration.** Judge provenance reuses existing `memory_journal` decision markers and
  `extensions_json` (`docs/storage-compatibility.md`).
- **No silent policy shift.** `judge: None` remains the default, opt-in state until a calibrated
  close-call evaluation achieves the `autonomy.md` Owner-agreement gate.
- **No generative replacement.** `Judge` never emits free-text rationales, rewritten memory bodies,
  extracted claims, verbatim anchors, or synthesized cognition records.
- **No `P3` read-path calls.** `recall`, `recall_context`, `search`, `assemble_mind_frame`, and
  `cognition_read` perform zero `Judge` calls.

---

## Contract Shape (System One Wire-Mirror & Zero-Network Bridge)

The `Judge` contract mirrors the typed request/response shape of System One (`POST /v1/systemone`)
without coupling MindCore core crates to any vendor SDK, HTTP client, or hardcoded model ID.

### Primitives & Wire DTOs (`crates/mindcore-spi/src/judge.rs`)

All DTOs are `serde`-only, enforce UTF-8 JSON without BOM, nested object depth within protocol
bounds, payload size within protocol bounds, and finite IEEE-754 floating-point numbers (exact large
identifiers and quantities are carried as strings).

| Type | Wire Shape | Contract Notes |
| --- | --- | --- |
| `JudgeRequest` | `{ model?, state, questions, assets? }` | `state` is structured JSON (`string \| object \| array`), partitioned to separate raw candidate data from recalled evidence. `questions` is a non-empty `BTreeMap<String, JudgeQuestion>`. Optional `model` pins a specific versioned backend ID; when both query and body supply `model`, they must agree. `assets` is optional and gated by backend capability. |
| `JudgeQuestion::Noul` | `{ type: "noul", instructions?, criteria?: { true?, false? } \| null }` | Binary calibrated probability `P(true)`. |
| `JudgeQuestion::Choice` | `{ type: "choice", instructions?, criteria: Map<String, EntryType> }` | Between 1 and 255 named options. **Option keys are sent to the model; question IDs are not.** Use semantic option keys (never `A` or `option_1`). |
| `JudgeQuestion::Score` | `{ type: "score", instructions?, criteria: Array<string \| object \| array> }` | Between 1 and 10 ordered 0-indexed levels. Array elements must not be `null`. |
| `JudgeQuestion::Box` | `{ type: "box", instructions? }` | Optional / feature-gated primitive for spatial localization. Core workflows do not assume backend `box` support. |
| `JudgeResponse` | `{ model: string, answers: Map<String, JudgeAnswer>, usage: JudgeUsage }` | `model` is the **resolved versioned ID** returned by the backend (may differ from a requested alias). **Latency is absent from the wire envelope** and must be measured client-side by the caller/bridge. |
| `JudgeAnswer::Noul` | `{ type: "noul", noul: f64 }` | Single `P(true) ∈ [0.0, 1.0]`. Carries **no `confidence` field**. |
| `JudgeAnswer::Choice` | `{ type: "choice", choice: string, confidence: f64, probabilities: Map<String, f64> }` | Selected key plus full probability distribution over requested option keys (summing to approximately `1.0`). |
| `JudgeAnswer::Score` | `{ type: "score", score: f64, confidence: f64, legend: Map<String, Value>, probabilities: Map<String, f64> }` | `score` is the 0-indexed expected value; `probabilities` keys are stringified indices (`"0"`, `"1"`, ...). |
| `JudgeAnswer::Box` | `{ type: "box", box: { top, bottom, left, right }, confidence: f64 \| null }` | Normalized `[0.0, 1.0]` edges; optional. |
| `JudgeUsage` | `{ input_tokens: u64, output_tokens: u64 }` | Token accounting for provenance and cost tracking. |

### Strict Response Validation (`validate_judge_response`)

Before any answer enters a workflow truth table, `validate_judge_response` rejects malformed or
out-of-contract payloads with `SpiError::InvalidJudgeOutput`:

1. Every requested question key is present in `answers` (no silent missing answers).
2. Each answer's `type` matches the requested question's `type`.
3. For `Choice`: `choice` is present in the requested `criteria` keys, and `probabilities` has exact
   key-set equality with the requested `criteria` keys (no missing options and no extra keys).
4. For `Score`: `probabilities` has exact key-set equality with the stringified indices
   `"0"`..`criteria.len() - 1` (no missing levels and no out-of-range or extra keys).
5. Every probability, `noul`, `score`, `confidence`, and `box` edge is finite (rejecting `NaN`,
   `+Infinity`, `-Infinity`) and within valid bounds (`[0.0, 1.0]` for probabilities, `noul`,
   `confidence`, and `box` edges; `[0.0, criteria.len() - 1]` for `score`).
6. Probability distributions for `Choice` and `Score` are checked for unit-mass sanity within
   floating-point tolerance (rejecting degenerate negative or wildly unnormalized vectors).
7. `model` is a non-empty string identifying the resolved model.

### Trait & Zero-Network Closure Bridge

- **`Judge: Send + Sync`** (object-safe trait):
  `async fn evaluate(&self, request: &JudgeRequest) -> Result<JudgeResponse, SpiError>;`
- **`SystemOneJsonJudge<F>`** (exact structural analog of `PromptReasoner<F>`):
  Wraps an async closure `Fn(String) -> Fut<Result<String, SpiError>>` that accepts serialized
  `JudgeRequest` JSON and returns raw `JudgeResponse` JSON. It performs request validation, JSON
  serialization/deserialization, client-side monotonic latency measurement, and
  `validate_judge_response` with zero network dependencies. Hosts may back `F` with:
  - an HTTP call to `POST /v1/systemone` (global or regional endpoint with bearer auth and optional
    compression/danger-zone headers managed outside core),
  - a self-hosted System One–compatible model server,
  - an NSHM host pull-bridge (planned in Wave 2), or
  - a deterministic offline replay/stub in tests and examples.

### Capability & Error Surface (`MindCapabilities<'a>`, `MindProviders`, `SpiError`)

- `MindCapabilities<'a>` gains `pub judge: Option<&'a dyn Judge>`.
- `MindProviders` gains `pub judge: Option<Arc<dyn Judge>>`.
- `SpiError` gains:
  - `JudgeUnavailable` — no `Judge` injected where a caller explicitly requires one.
  - `JudgeFailed(String)` — transport, auth, rate-limit, overload, deadline, or backend error.
  - `InvalidJudgeOutput(String)` — malformed JSON or `validate_judge_response` failure.
- `workflow_reject` in `crates/mindcore-runtime/src/providers.rs` maps these variants explicitly
  without leaking internal provider details into wire error messages.
- **Exhaustiveness accuracy note:** In the current codebase, `MindCapabilities<'a>`,
  `MindProviders`, and `SpiError` are **not** `#[non_exhaustive]` (adding fields or variants is a
  breaking `0.x` minor change per `docs/semver.md`, cut only via `.github/workflows/new-release.yml`,
  never by manual `Cargo.toml` edits in feature PRs). By contrast, `CognitiveTaskKind`,
  `SettlementDraft<'a>`, and `ProposalDraft<'a>` **are** `#[non_exhaustive]`.
- For JS/TS hosts (`mindcore-nshm`), Wave 2 adds an additive `set_judge(...)` method matching
  `set_embedder(...)` rather than changing the arity of `set_providers`.

---

## `Judge × Reasoner` Capability Matrix

| Capabilities `(Judge, Reasoner)` | Runtime Behavior | Safety & Escape Hatch |
| --- | --- | --- |
| `(None, None)` | Unchanged legacy baseline: `absorb` uses deterministic lexical classification and stages `Pending`; `deliberate` and `consolidate` return `SpiError::ReasonerUnavailable`. | Unchanged. |
| `(None, Some(R))` | **Zero-change legacy path.** All existing workflows run through `Reasoner` identically; existing workflow tests execute unmodified on this path (`#53` AC). | `HumanReviewPolicy`, `escalate`. |
| `(Some(J), Some(R))` | **Cascade mode.** Qualified judgment legs bundle atomic questions (including companion Noul and safety redlines) into a single `Judge::evaluate` call. High-certainty, non-generative verdicts settle via the Rust truth table, `WriteLint`, CAS citation validation, `DomainLens::validate_proposal`, and `PolicyHook`. Uncertain, bimodal, band-edge, redline-triggered, or generative legs escalate/fall back to `Reasoner`. | `Judge` errors never coerce to `"no"` or `drop`; they return typed `SpiError` or explicit `escalate`. |
| `(Some(J), None)` | **Safe judge-only mode (`OD-004`).** Executes only deterministic, non-generative judgments (e.g., verbatim `promote`, `drop` with structured template rationale, `escalate`, clear `no_change`, clear `accept`/`reject`, or `Access::None` short-circuit). Any leg requiring free-text generation, rewriting, verbatim anchor extraction, or escalation due to uncertainty returns `SpiError::ReasonerUnavailable` or holds `Pending`. | Never fabricates generated text or crosses visibility scopes. |

---

## Qualified Decision-Point Table

Existing `Reasoner` callsites couple closed-schema classification with free-text or span generation.
Integrating `Judge` therefore splits each hybrid callsite into a **judgment leg** (`Judge` + Rust
truth table) and a **generation leg** (`Reasoner`).

| # | Callsite / Symbol | Task / Methodology | Class | Judgment Leg (`Judge` when supplied) | Generation / Escalated Leg (`Reasoner`) |
| --- | --- | --- | --- | --- | --- |
| 1 | `crates/mindcore-spi/src/workflows.rs` (`decide`, via `absorb` / `absorb_pending`) | `CognitiveTaskKind::Absorb` (`mindcore-memory-promote-v1`) | Hybrid | **Primary Wave 1 leg.** Bundled atomic questions: `is_lasting_fact`, `is_noise`, `is_multi_fact`, `is_duplicate_of` (Choice + companion Noul over bounded supplied records), `supersedes_existing`, `contradicts_existing`, and safety redline Nouls (injection/ambiguity). Fast-settles high-certainty verbatim `promote`, template-reason `drop`, or `escalate`. | `fragment` (2+ new atomic `{kind, text}` items), rewriting `update`, free-text `rationale`, and any uncertain/band-edge/contradiction/redline result. |
| 2 | `crates/mindcore-spi/src/workflows.rs` (`SpiMindWorkflows::consolidate`) | `CognitiveTaskKind::Consolidate` (`mindcore-consolidate-v1`) | Hybrid (Gen-heavy) | **Cluster pre-gate.** Checks `has_durable_pattern`, `has_contradiction`, `stale_entry_present`. Fast-settles clear `no_change` or `escalate`. | Synthesizing `distill_knowledge` (`canonical_name`, `summary`) and `append_cognition` (`CognitionRecord`). |
| 3 | `crates/mindcore-spi/src/workflows.rs` (`deliberate_attempt`) | `CognitiveTaskKind::Deliberate` (`mindcore-deliberate-v1`, feature `deliberation`) | Generation | Deferred; future optional pre-gate (`none` vs `promote` screening) only after Wave 1 evaluation. | Full verdict rationale, citations, and `CognitionRecord` synthesis remain on `Reasoner`. |
| 4a | `crates/mindcore-runtime/src/ingest.rs` (`drive_role_call` extract) | `CognitiveTaskKind::IngestExtract` (`mindcore-source-memory-v1`) | Generation | None. | Permanently on `Reasoner` (extracting anchored text claims). |
| 4b | `crates/mindcore-runtime/src/ingest.rs` (`drive_role_call` review) | `CognitiveTaskKind::IngestReview` (`mindcore-source-memory-v1`) | Hybrid | Per-claim support and conflict judgment fast-pathing clear `accept` or `reject` (with structured template rationale). | `revise` (rewritten claim text/kind) and uncertain/ambiguous claims. |
| 5a | `crates/mindcore-runtime/src/ingest/production_step.rs` (`IngestRole::Access`) | `mindcore-perspective-v2` | Hybrid | 4-option substantive `access_kind` Choice (`experienced \| learned \| receipt \| own_record`) paired with companion null-`Noul` `any_access_fits`; when `any_access_fits` falls in `JudgeBand::No`, `ChoiceGate::NoApplicableOption` maps to `IngestAccessJudgeOutcome::NoneShortCircuit` (`access: "none"`). | Verbatim byte-for-byte `anchors` and `date_quote` extraction for substantive non-`none` documents, plus uncertain or redline cases. |
| 5b | `crates/mindcore-runtime/src/ingest/production_step.rs` (`IngestRole::Extractor`) | `mindcore-perspective-v2` | Generation | None. | Permanently on `Reasoner`. |
| 5c | `crates/mindcore-runtime/src/ingest/production_step.rs` (`IngestRole::Reviewer`, documents) | `mindcore-perspective-v2` | Hybrid | Same as 4b (`accept`/`reject` fast-path). | Same as 4b (`revise` and uncertain items). |
| 5d | `crates/mindcore-runtime/src/ingest/production_judgment.rs` (`IngestRole::Synthesis`) | `mindcore-perspective-v2` | Generation | None. | Permanently on `Reasoner`. |
| 5e | `crates/mindcore-runtime/src/ingest/production_judgment.rs` (`IngestRole::Reviewer`, judgments) | `mindcore-perspective-v2` | Hybrid | Same as 4b (`accept`/`reject` fast-path). | Same as 4b (`revise` and uncertain items). |
| 6 | `crates/mindcore-spi/src/routing/route.rs` (`route_session`) | `CognitiveTaskKind::Route` (`ActiveRecallRouter`) | Hybrid (separate trait) | Not bound to `MindProviders` by default (`router: None`). Future opt-in only. | Intent prose and directives stay with `ActiveRecallRouter`. |
| 7 | `CognitiveTaskKind::Rerank` | Reserved enum variant (no current production callsite) | Pure | Only naturally pure-judgment primitive; reserved for future explicit write-side candidate ordering or explicitly authorized non-default routing. | None. |
| D | `recall`, `recall_context`, `search`, `assemble_mind_frame`, `cognition_read`, `RetrievalMod` | Read & frame assembly paths | **`P3` Protected** | **Strictly zero `Judge` calls.** Asserted by counting-stub tests. | **Strictly zero `Reasoner` calls.** |

### Parallel Bundling & Speculative Fan-Out

All atomic questions that share the same `state` snapshot for a workflow leg are bundled into a
**single** `Judge::evaluate` call, including speculative branch questions that the Rust truth table
may discard when an earlier predicate short-circuits. Issue a second `Judge` call only when the
first response causes Rust to fetch new evidence/state, construct dynamic `Choice` options, or
isolate context to prevent distractor bleed.

---

## Escalation Rules & Failure Semantics

### Why Naive Scalar `confidence < T` Is Rejected

A single scalar `confidence < T` gate is unsafe across System One primitives:

1. **`Noul` has no wire `confidence` field.** Its normalized certainty is `|2p - 1|`, which folds
   low and high probabilities symmetrically and loses directionality when thresholds are asymmetric
   by action risk.
2. **`Choice` `confidence` is a linear rescaling of `p_max` for fixed `n`.** For `n >= 2`, under
   `confidence = (p_max - 1/n) / (1 - 1/n)` (defined as `1.0` when `n = 1`), the same threshold
   means `p_max = 0.75` for `n = 2`, `0.67` for `n = 3`, and `0.55` for `n = 10` — drifting across
   question shapes and hiding how close the runner-up option is.
3. **`Score` expected value hides bimodal splits.** For `n >= 2`, under
   `confidence = max(0, 1 - sum(p_i * |i - m|) / MAD_unif)` (defined as `1.0` when `n = 1`, where
   `m` is the peak level and `MAD_unif = (1/n) * sum(|i - (n-1)/2|)`), a sharp disagreement
   `(0.5, 0.0, 0.5)` yields a middle expected score with `confidence = 0.0`, while an adjacent
   boundary split `(0.0, 0.52, 0.48)` can slip past a loose confidence threshold.

### Per-Primitive Gate Rules

The initial thresholds below are **starting calibration parameters** defined in
`JudgeThresholds::default()` (`crates/mindcore-spi/src/judge.rs`) — configurable per rule and
subject to the `L0` calibration gate, never hardcoded as immutable truth. In particular, the code
defaults carry `choice_min_margin_ratio` (`2.0`), `companion_noul_low` / `companion_noul_high`
(`0.3` / `0.7`), `score_bimodal_edge_mass` (`0.25`), and `redline_trigger_low` (`0.3`); the offline
fixture `fixtures/judge-eval/stream-v1.json` records starting calibration bounds including a
stricter `choice_margin_ratio_min` (`2.5`) override for its narrow-margin escalation case.

| Primitive | Routing Rule | Escalation Trigger |
| --- | --- | --- |
| **`Noul`** (3-band) | `p < 0.3` → `No`; `p > 0.7` → `Yes`; `0.3 <= p <= 0.7` → `Escalate` | Any value in the unsettled middle band `[0.3, 0.7]` (tighter asymmetric bands may be set for destructive actions such as `drop` or `update`). |
| **`Choice` + companion `Noul`** | Must pass **all three** checks: (1) companion `Noul` ("does any option fit?") `> 0.7`; (2) selected `p_max` meets the action-risk floor; (3) margin ratio `p_max / p_second` clears the minimum separation ratio (when `n >= 2` and `p_second > 0`). | Companion `Noul` `<= 0.7` (especially `< 0.3`, rejecting out-of-domain forced picks), low `p_max`, or tight `p_max / p_second` ratio. |
| **`Score`** (full distribution) | Inspect full `probabilities` map, never expected `score` alone: check `confidence`, check bimodal mass (non-adjacent levels each holding significant mass), and check summed tail probability across action boundaries (e.g., `p[k] + p[k+1] >= threshold`). | Bimodal split (e.g., `(0.5, 0.0, 0.5)`), boundary-crossing tail mass (e.g., `(0.0, 0.52, 0.48)`), or low dispersion confidence. |
| **Rule cascade (`max` semantics)** | Combine all safety/redline `Noul` checks with logical **`max` / OR** semantics (e.g., `contains_prompt_injection`, `contradicts_existing`, `contradiction_ambiguous`, `cross_scope_risk`). | **Any single** fired or unsettled redline `Noul` escalates immediately. Risk signals are never averaged away by clean sibling answers. |

### Strict Error Semantics (`error != "no"`)

**A `Judge` failure is never equivalent to `"no"`, `false`, `no_change`, or `drop`.**

- Transport/auth/rate-limit/overload errors (`400`, `401`, `413`, `415`, `422`, `429` with
  `retry-after`, `529` overloaded, timeouts, connection errors) map to `SpiError::JudgeFailed` (or
  `SpiError::DeadlineExceeded` when the workflow deadline expires).
- Malformed JSON, non-UTF-8/BOM, missing answer keys, answer `type` mismatch, unknown `Choice` key,
  out-of-range `Score` key, or `NaN`/infinite/out-of-`[0,1]` probabilities map to
  `SpiError::InvalidJudgeOutput`.
- Workflows either return the typed `SpiError` unchanged or convert it into an explicit `escalate`
  (never silent `drop`, `no_change`, or `"no"`). Where a write attempt may already have committed,
  `OUTCOME_UNCERTAIN` honesty (`P2`) remains intact.

---

## Typed Three-Layer `JudgeCriteria` Contract (`OD-005`)

System One models consume structured `state`, `questions`, and `criteria` rather than free-form
prose prompts. Flattening prose `PromptExtension` text into `criteria` would weaken atomicity and
schema validation. `Judge` therefore mirrors `OD-005` with a **typed three-layer contract**:

1. **Layer 1 — Immutable Base Contract (`BaseContract`)**:
   Owned by MindCore (`crates/mindcore-spi/src/judge.rs`). Locks the question IDs, primitive types,
   required companion `Noul` pairings, `Choice` option vocabulary, in-scope action invariants (no
   cross-scope `promote_record`), redline `Noul` checks, and escalation truth table. Cannot be
   removed, renamed, or weakened by lower layers.
2. **Layer 2 — Built-In Product Rubrics (`mindcore.*`)**:
   Deterministic, versioned criteria modules aligned with MindCore's memory, consolidation, and
   ingest methodologies (reserved `mindcore.` namespace, matching `crates/mindcore-spi/src/prompts.rs`).
   Concrete `true`/`false` descriptions (avoiding bare `"not X"`), standalone `Score` levels, and
   aligned polarity (`true` = affirmative / rule-broken).
3. **Layer 3 — Host & `DomainLens` Additive Extensions**:
   Optional typed additive redline `Noul` questions or additive criteria clarifications supplied by
   the host or derived from `DomainLens`. **Fail-closed validation** rejects any extension that:
   - uses the reserved `mindcore.` prefix,
   - collides with, removes, or renames a Layer 1 or Layer 2 question ID or `Choice` option key,
   - injects `null` into `Score` criteria levels, or
   - attempts to lower Layer 1 escalation thresholds or suppress a redline rule.

   Any fired Layer 3 redline `Noul` feeds directly into the `max`-rule escalation cascade.

---

## Partitioned `state` Anti-Echo & Jaggedness Mitigations

### Partitioned `state` (Preventing Recursive Memory Echoes)

Every `JudgeRequest::state` JSON object strictly separates untrusted/new candidate material from
prior recalled context:

- `candidate`: the raw input item under evaluation (with provenance kind and caller-admitted text).
- `recalled_records` (or `existing_entries`): bounded live evidence already stored in the Mind,
  labeled explicitly as prior memory.
- `task_facts`: deterministic facts pre-computed in Rust (e.g., parsed dates, counts, exact ID
  equality flags, lexical overlap flags).

Every question's `instructions` references fields explicitly via backtick dot-paths (for example,
`` `candidate.text` `` vs `` `recalled_records` ``) and reminds the model that question IDs are
not transmitted. This prevents recalled memories from echoing back as "new" durable facts.

### Known Model Jaggedness Mitigations

| Limitation | MindCore Mitigation |
| --- | --- |
| Weak arithmetic, counting, and date/time ordering | Extract discrete fields or tokens only; execute all counts, numeric thresholds, date comparisons, and exact ID lookups in Rust. |
| Literal reading; weak indirection and double negatives | Ask one atomic observable judgment per question (no compound `and`/`or`); use concrete affirmative phrasing and concrete `false` criteria. |
| `Choice` option-order bias (early-option favoritism) | Use semantic option names and run option-order permutation pairs in `fixtures/judge-eval/stream-v1.json`; track `choice_order_flip_rate`. |
| Context rot from irrelevant `state` | Pass only the bounded live evidence page (`ABSORB_PAGE_ITEMS` / admitted cluster records) with extraneous metadata stripped. |
| Adversarial text / prompt injection | Include dedicated `contains_prompt_injection` redline `Noul` feeding the `max`-rule cascade, and pass all resulting drafts through `WriteLint`, `DomainLens::validate_proposal`, and `PolicyHook`. |
| No text generation | Keep `fragment`, rewriting `update`, `consolidate` synthesis, `deliberate`, claim extraction, `revise`, and verbatim anchors on `Reasoner`. |

---

## Zero-Migration Provenance Design (`OD-005`)

No SQLite migration is added (`tooling/migrations/migrations.lock.json` remains unchanged). Audit
provenance for every `Judge`-assisted decision is serialized via `JudgeProvenance` into existing
`memory_journal` decision markers (and `extensions_json` where carried) as structured JSON
containing:

- `model`: the **resolved versioned ID** returned by `JudgeResponse::model` (never only the
  requested alias).
- `contract_digest`: deterministic BLAKE3 digest of the composed Layer 1 + Layer 2 + Layer 3
  `ComposedJudgeCriteria` contract.
- `usage`: `{ input_tokens, output_tokens }` from `JudgeUsage`.
- `escalated`: boolean indicating whether the decision escalated beyond direct `Judge` handling.
- `escalation_reason`: optional string present when escalated to `Reasoner` or held `Pending`.
- `route`: compact route label emitted by the workflow (for example `judge_direct_promote`,
  `judge_direct_drop`, `judge_redline_escalate`, `judge_escalated_to_reasoner`,
  `judge_only_pending`, `judge_only_reasoner_unavailable`, `judge_consolidate_no_change`,
  `judge_consolidate_redline_escalate`, `judge_policy_human_review`, `judge_policy_rejected`,
  `judge_ingest_access_none`, `judge_ingest_review_accept`, or `judge_ingest_review_reject`).
- `signals`: compact non-PII probability/band summary per question ID.

Client-side monotonic latency is not present in the System One wire envelope and is measured by the
caller or outer adapter when tracking `judgment_p95_latency_and_cost_ratio`.

---

## `P1`–`P6` Compliance Checklist

| Principle | Requirement | Enforcement |
| --- | --- | --- |
| **`P1` — ACL-First & Live Admission** | Build candidate snapshot, verify live grants, subject fence, and space freeze **before** invoking `Judge::evaluate`, and re-verify inside the write transaction. Never cache `Judge` verdicts across Minds, subjects, or principals. | Runtime workflow guards + revoked-grant / cross-Mind tests. |
| **`P2` — Single Write Boundary & Honest Receipts** | `Judge` never writes storage. Outputs pass through `WriteLint`, typed provenance, CAS citation revalidation, `DomainLens::validate_proposal`, `PolicyHook::evaluate_settlement`, and idempotent receipts. Failures never coerce to `"no"`/`drop`; preserve `OUTCOME_UNCERTAIN`. | Error-injection tests + `validate_judge_response` + existing write-boundary tests. |
| **`P3` — Read Purity & Deterministic Frames** | Zero `Judge` calls, zero `Reasoner` calls, and zero mutations on `recall`, `recall_context`, `search`, `assemble_mind_frame`, and `cognition_read`. | Counting-stub `Judge` test asserting zero calls on all read paths. |
| **`P4` — Zero-Mod, Zero-Network Core** | Core crates and default `mindcore-cli` carry zero HTTP/TLS/network client dependencies. Upstream `spoke-*` untouched. Domain rules enter via Layer 3 `JudgeCriteria` / `DomainLens` / `PolicyHook`. | `cargo tree -p mindcore-spi -e normal` and `cargo tree -p mindcore-runtime -e normal`. |
| **`P5` — Capability-Graded Autonomy** | `judge: None` keeps legacy `Reasoner` behavior with unmodified workflow tests passing. Explicit `HumanReviewPolicy` and `escalate` escape hatches stay intact. No automatic cross-scope `promote_record`. | 2×2 matrix tests + unmodified legacy workflow suite + `contradiction_ambiguous` safety gate. |
| **`P6` — Append-Only Storage & Machine Authority** | Zero edits to locked migrations; zero new migration required for provenance; version/SemVer facts link owning manifests (`Cargo.toml`, `docs/semver.md`, `docs/storage-compatibility.md`, `tooling/migrations/migrations.lock.json`). | `node tooling/migrations/check.mjs`, `node tooling/semver/check.mjs --static`, `mstar-harness lint`. |

---

## Calibration Gate & Kill Criteria (`autonomy.md` `L0`)

Per [`.agents/decisions/autonomy.md`](../../decisions/autonomy.md), `judge: None` remains the
opt-in default until a calibrated close-call evaluation against Owner rulings meets **all**
guardrails:

- **Owner close-call agreement**: `>= 85%` (`< 85%` → mandatory `L0` stop; keep `judge: None`
  opt-in).
- **Promotion quality & safety**: maintain `promotion_quality_f1 >= 0.90`,
  `novel_false_drop_or_update_rate <= 0.05`, zero `contradiction_ambiguous` destructive bypasses,
  zero `P3` read-path `Judge` calls, and zero error-to-`"no"`/`drop` coercions.
- **Offload & efficiency targets** (real-stream baseline currently `unknown`):
  - `reasoner_offload_rate`: target `>= 70–85%` of qualified judgment legs.
  - `judgment_p95_latency_and_cost_ratio`: track toward substantial reduction vs `Reasoner`-only.
- **Kill / narrow criteria**:
  - `< 85%` Owner close-call agreement → keep `judge: None` opt-in; inspect `state` partitioning,
    atomic decomposition, and criteria clarity (do not tune phrasing to single test items).
  - `< 40%` `reasoner_offload_rate` → narrow `Judge` to the highest-value single decision point
    (e.g., `Rerank` or safety redline pre-screening) instead of full multi-workflow rollout.
  - `> 5%` novel false `drop` or destructive `update` → tighten escalation bands and route back to
    `Reasoner`.

---

## Cross-References

- **Runnable example** (Wave 1 Track 1B): `crates/mindcore-runtime/examples/custom_judge.rs`
  (demonstrates injecting `SystemOneJsonJudge` into `Mind` to serve a judgment and handle
  escalation/fallback).
- **Offline calibration & safety fixture** (Track 1A):
  [`fixtures/judge-eval/stream-v1.json`](../../../fixtures/judge-eval/stream-v1.json) and
  [`fixtures/judge-eval/README.md`](../../../fixtures/judge-eval/README.md).
- **Wave 2 evaluation harness**: `crates/mindcore-consumer-tests/tests/judge_capability.rs`
  (exercises `fixtures/judge-eval/stream-v1.json`, `fixtures/promotion-eval/stream-v1.json`, the
  `2×2` capability matrix, frozen-space/grant/lens/`WriteLint`/CAS guards, `archived`/`fenced`
  legacy parity, active-space `ingest` Reviewer receipts, and `P3` read-purity counting stubs).
