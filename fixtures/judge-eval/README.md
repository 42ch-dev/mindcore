# Judge Evaluation Fixture (`mindcore-judge-eval-v1`)

This directory holds deterministic, annotated offline calibration and safety cases for MindCore's
`Judge` role (System One / Jev-compatible decision contract), as specified in
[`.agents/specs/architecture/judge-capability.md`](../../.agents/specs/architecture/judge-capability.md).

The fixture requires **zero network calls** and **zero live API credentials**. It is intended for
unit tests in `crates/mindcore-spi` / `crates/mindcore-runtime` and the Wave 2 consumer harness
(`crates/mindcore-consumer-tests/tests/judge_capability.rs`).

## Files

- `stream-v1.json` — annotated requests, recorded/synthetic wire responses, injected wire/parse
  errors, and dual-mode expected routing outcomes using schema identifier
  `mindcore-judge-eval-v1`.

## Schema Overview

- `schema`: literal string `"mindcore-judge-eval-v1"`.
- `model_pin`: symbolic fixture model label representing a resolved versioned model ID returned by
  the backend (never a floating alias).
- `thresholds`: initial starting policy parameters used to evaluate the fixture cases (aligned
  with `.agents/specs/architecture/judge-capability.md` and `JudgeThresholds::default()` in
  `crates/mindcore-spi/src/judge.rs`, with a stricter fixture-level `choice_margin_ratio_min`
  override for the narrow-margin escalation case):
  - `noul_no_max` (`0.3`), `noul_yes_min` (`0.7`) (matching `noul_low` / `noul_high`)
  - `choice_companion_noul_min` (`0.7`), `choice_p_max_min` (`0.7`), `choice_margin_ratio_min` (`2.5`; code default `choice_min_margin_ratio` is `2.0`)
  - `score_confidence_min` (`0.5`), `score_boundary_tail_max` (`0.3`) (plus code defaults `score_bimodal_edge_mass` `0.25` and `redline_trigger_low` `0.3`, and `companion_noul_low` `0.3` / `companion_noul_high` `0.7`)
  - `owner_close_call_agreement_min` (`0.85`, per `.agents/decisions/autonomy.md` `L0`)
- `seed_records`: minimal baseline live records referenced by duplicate, contradiction, and
  anti-echo scenarios.
- `cases`: array of scenario entries, each containing:
  - `id`: unique scenario identifier.
  - `category`: scenario class (`noul_band`, `choice_companion_noul`, `choice_permutation`,
    `score_distribution`, `safety_redline`, `wire_or_parse_error`, `contradiction_ambiguous`,
    `hybrid_leg`, or `anti_echo`).
  - `workflow_leg`: `absorb`, `consolidate`, `ingest_review`, or `ingest_access`.
  - `request`: System One–shaped `JudgeRequest` JSON with partitioned `state` (`candidate`,
    `recalled_records`, `task_facts`).
  - `response` (valid/invalid payload cases) **or** `raw_response` (malformed JSON / `NaN` cases)
    **or** `error_injection` (HTTP/transport/timeout errors).
  - `expected`:
    - `validation`: `"ok"`, `"invalid_judge_output"`, `"judge_failed"`, or `"deadline_exceeded"`.
    - `with_reasoner`: expected outcome under `(Some(Judge), Some(Reasoner))`.
    - `judge_only`: expected outcome under `(Some(Judge), None)`.
    - `coerced_to_no`: always `false` (enforces the strict `error != "no"` invariant).
  - Optional metadata: `permutation_pair_id`, `permutation_order`, `expect_order_flip_detected`,
    `owner_label`, `notes`.

## Covered Scenario Classes

1. **Noul 3-band routing**: clear low (`< 0.3`), clear high (`> 0.7`), inclusive lower/upper band
   edges (`0.3`, `0.7`), and mid-band unsettled (`0.51`).
2. **Choice + companion null-Noul**: in-domain clear pick over the four substantive `ingest_access`
   options (`experienced`, `learned`, `receipt`, `own_record`) paired with companion Noul
   `any_access_fits`, `Access::None` short-circuit when `any_access_fits` falls below the low band
   (`0.05` -> `ChoiceGate::NoApplicableOption` -> `IngestAccessJudgeOutcome::NoneShortCircuit`),
   out-of-domain forced pick (`p_max = 0.96` with companion `Noul = 0.02`, rejected by
   `evaluate_choice_gate`), low `p_max`, and `p_max` above floor with narrow `p_max / p_second`
   margin. All valid `Choice` fixture confidences match `choice_confidence(p_max, n)`.
3. **Choice option-order permutation pairs**: one order-invariant pair and one early-option-bias
   pair where swapping option order flips the selected winner (detected via `choice_order_flip`).
4. **Score distributions**: bimodal split `(0.5, 0.0, 0.5)`, adjacent boundary-crossing split
   `(0.0, 0.52, 0.48)`, and concentrated high-certainty distribution `(0.02, 0.05, 0.93)`.
5. **`max`-style safety & prompt-injection redlines**: high injection risk with clean siblings,
   unsettled mid-band injection risk, and Layer 3 additive host redline trigger.
6. **Wire, transport, and strict validation errors**: HTTP `400`, `401`, `422`, `429`
   (`retry_after_secs`), `529`, deadline timeout, malformed JSON, non-finite `NaN` probability,
   above-`1.0` and negative probabilities, missing answer key, mismatched answer `type`, unknown
   `Choice` key, out-of-range `Score` probability key, and empty `model` string — every case
   asserts `coerced_to_no: false`.
7. **`contradiction_ambiguous` safety gate**: both clear-high and mid-band ambiguous
   contradictions must escalate in both capability modes with zero destructive `update` or `drop`.
8. **Hybrid & anti-echo legs**: `absorb` multi-fact requiring `fragment`, `consolidate` `no_change`
   vs distillation handoff, `ingest` review `accept` / `reject`, and anti-echo duplicate detection
   against `recalled_records`.

## Calibration Note

Real-stream accuracy, calibration curves (ECE/Brier), and Owner close-call agreement for live
System One / Jev backends remain `unknown` until evaluated under an explicitly authorized
Owner-approved run. Keeping `judge: None` as the default opt-in state enforces the `>= 85%`
agreement gate in `.agents/decisions/autonomy.md`.
