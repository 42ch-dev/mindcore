# Consolidation Evaluation Fixture

This directory holds the deterministic evaluation corpus consumed by
[`crates/mindcore-consumer-tests/tests/cross_layer_consolidation.rs`](../../crates/mindcore-consumer-tests/tests/cross_layer_consolidation.rs)
to falsify explicit cross-layer consolidation (Memory → Knowledge / Cognition)
over the public `mindcore-runtime` API.

## Files

- `stream-v1.json` — seeded memory records, existing live Knowledge entries, and
  annotated consolidation cases using schema identifier `mindcore-consolidation-eval-v1`.

## Schema Overview

- `schema`: literal string `"mindcore-consolidation-eval-v1"`.
- `seed_records`: subject Memory records seeded prior to consolidation.
  - `tier: "target"` records form convergent clusters and an escalation conflict
    pair; `tier: "background"` records are distractors.
  - `cluster` names the logical topic (`backup`, `deploy`, `retention`, `noise`).
  - Each record carries `id`, `tier`, `cluster`, `text`, and `concept_tags`.
- `seed_knowledge`: existing live non-spec, non-carrier Knowledge entries.
  - `ke_stale_backup_policy` is stale and should be superseded by the distilled
    backup fact; `ke_unrelated_office_policy` must remain untouched.
  - Each entry carries `entry_id`, `entry_type`, `canonical_name`, `summary`,
    `status`, and `concept_tags`.
- `cases`: annotated expected consolidation actions:
  - `distill_knowledge` → new `fact` KnowledgeEntry citing `cited_seed_ids`;
    optional `supersedes_entry_id` retires the named stale entry.
  - `append_cognition` → CognitionRecord over `cited_seed_ids` carrying `statement`.
  - `escalate` → structured escalation with `rationale` and
    `proposed_action` citing `cited_seed_ids`.
  - `no_change` → no proposal and no write.
  - Each case carries `id`, `action`, `concept_tags`, `cited_seed_ids`, and
    action-specific fields (`canonical_name`, `summary`, `entry_type`,
    `supersedes_entry_id`, `statement`, `rationale`, `proposed_action`).

## Concept-Vector Encoding

The consumer test builds a deterministic unit-vector `Embedder` over a fixed
orthogonal space:

- Named `concept:*` tags shared by convergent records, Knowledge entries, and
  cases map to dedicated orthogonal basis dimensions in the first half of the
  vector.
- Background records and unmapped texts fall back to a deterministic hash-based
  unit vector in the second half of the vector.
- Related concepts therefore have cosine similarity `1.0`, while unrelated
  concepts and background distractors have cosine similarity `0.0`, producing
  stable hybrid clustering without external embedding models or network calls.

## Scenario Protocol

Every scenario runs on an isolated `MindStore` backed by a real temporary SQLite
database, using the public `mindcore-runtime` API only. The scripted `Reasoner`
inspects `system_prompt` for `mindcore-consolidate-v1`, the Layer 1 invariants
(`Precedence invariant`, `Strict in-scope invariant`), every embedded Layer 2
module id from `builtin_consolidate_modules()`, and any Layer 3 extension or
`DomainLens` guidance; it then replies with closed-schema JSON derived from the
fixture case and the runtime record id mapping.

Covered scenarios:

1. Autonomous distillation, supersession, and cognition append with default
   `BoundedAutoPolicy`, no `PolicyHook`, no `DomainLens`, and no `journal_dir`.
2. Layer 3 `PromptExtension` and `DomainLens` composition without weakening
   Layer 1.
3. `HumanReviewPolicy` holding every proposal as `Escalated` with zero writes.
4. `escalate` reporting structured rationale and citations with zero writes.
5. Custom `PolicyHook` rejection returning `policy_rejected` with zero writes.
6. Hallucinated record or Knowledge citations failing closed with zero writes.
7. Write Lint violations (secret-like tokens) failing closed with zero writes.
8. Idempotent replay (zero provider calls and zero writes) and mismatched
   idempotency conflict refusal.
9. Revoked `recall` / `knowledge_read` / `knowledge_write` grants refusing with
   zero writes; `ReadOnly` handles returning `READ_ONLY_SECONDARY`.
10. Pure read paths (`recall`, `recall_context`, `search`, `cognition_read`)
    never invoking consolidation or writing.
11. Lexical/recency degradation without an embedder and with an embedder
    returning `EmbeddingsUnavailable`.
12. `max_records` bounds (`0` and `257` refused) and per-target action
    restrictions failing closed.
