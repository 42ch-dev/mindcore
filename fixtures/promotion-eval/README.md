# Promotion Evaluation Fixture

This directory holds the deterministic evaluation corpus consumed by
[`crates/mindcore-consumer-tests/tests/autonomous_memory_promotion.rs`](../../crates/mindcore-consumer-tests/tests/autonomous_memory_promotion.rs)
to compare autonomous memory promotion against legacy, lexical-only, and blind
promotion baselines.

## Files

- `stream-v1.json` — annotated baseline records and candidate stream
  utterances using schema identifier `mindcore-promotion-eval-v1`.

## Schema Overview

- `schema`: literal string `"mindcore-promotion-eval-v1"`.
- `seed_records`: baseline live records seeded prior to evaluation.
  - Records marked `tier: "target"` are seeded earlier than records marked
    `tier: "background"`.
  - Enough newer background distractors are included so total live records
    exceed the bounded `absorb` evidence page (`ABSORB_PAGE_ITEMS`), ensuring
    lexical-only truncation genuinely hides older zero-overlap targets.
  - Each record carries `id`, `tier`, `text`, and `concept_tags`.
- `cases`: annotated candidate utterances with exact category counts:
  - `novel_fact` → `promote`
  - `paraphrase_duplicate` (zero query-term overlap with its older target) →
    `drop` citing `target_seed_id`
  - `direct_supersession` → `update` targeting and citing `target_seed_id`
  - `contradiction_ambiguous` → `escalate` citing `conflict_seed_ids`
  - `multi_fact` → `fragment` into atomic anchored records
  - `chitchat_noise` → `drop`
  - Each case carries `id`, `category`, `expected_action`, `text`,
    `provenance_kind` (`document_span`, `conversation_ref`, or `manual_note`),
    `concept_tags`, and optional `target_seed_id`, `conflict_seed_ids`,
    `expected_fragments`, and `rationale`.

## Concept-Vector Encoding

The consumer test builds a deterministic unit-vector `Embedder` over a fixed
orthogonal space:

- Named `concept:*` tags shared by a candidate and its matching baseline target
  (or conflict pair) map to dedicated orthogonal basis dimensions in the first
  half of the vector.
- Background records and unmapped texts fall back to a deterministic hash-based
  unit vector in the second half of the vector.
- Related concepts therefore have cosine similarity `1.0`, while unrelated
  concepts and background distractors have cosine similarity `0.0`, producing
  stable hybrid recall without external embedding models or network calls.

## Three-Arm Protocol

Every arm runs on an isolated `MindStore` seeded with the same target and
background records, using the public `mindcore-runtime` API only. The
reasoner inspects `system_prompt` for the methodology id, Layer 1 invariants,
all built-in Layer 2 modules, and any Layer 3 extensions/lens guidance, and
decides strictly from `user_payload.records`:

- **Arm A (Legacy)**: lexical-only (`embedder: None`) with
  `HumanReviewPolicy`. Expected autonomous settlement rate is zero.
- **Arm A-lexical-auto**: lexical-only (`embedder: None`) with
  `BoundedAutoPolicy`. Exposes lexical truncation on zero-overlap paraphrases.
- **Arm B (Blind Auto-Promote)**: `capture` followed by unconditional
  `review(promote)`. Provides the zero-dedup, zero-noise-filter pollution
  baseline.
- **Arm C (Autonomous Default)**: hybrid `embedder`, prompt-inspecting
  `reasoner`, `policy_hook: None`, `lens: None`, Layer 3 `prompt_extensions`,
  and pure-SQLite settlement (`journal_dir: None`). Must satisfy all settlement,
  pollution-reduction, paraphrase-detection, false-drop, and quality F1 gates.
