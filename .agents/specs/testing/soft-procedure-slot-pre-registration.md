# Testing: soft-procedure slot pre-registration

## Scope

The frozen registration of the soft-procedure slot (`2026-12-02-soft-procedure-slot.md`): the
reserved section kind, the part budget `B_proc` and its unit, the packing and charge order, the
continuation and oversized-descriptor shapes, and the exclusion lists the part obeys.

Covered: the `procedure` section kind; `B_proc`; the tokeniser the budget counts in; the three-part
`M1` order; the truncation and oversized-descriptor shapes; the `M1_hard` / `M1_proc` meter split;
the corpus collision scan and its resolution; the Phase 1A exclusion.

Not covered: an `M1` Mod part — no kernel `CognitiveMod` frame projection exists; the one shipped
Mod seam, `RetrievalMod`, filters or re-orders `M2` and never contributes to `M1`; a procedure Fact
`entry_type`; a scene-applicability field; a procedure reserve (procedures are truncated, never
reserved); automatic migration of soft content into procedures; Phase 1B host tuning.

## Position and base

- Frozen at base `main@c3a4650`, where M19 is merged and no `procedure` kind, `B_proc` or procedure
  part exists in any crate.
- The slot is post-gate (SPS: Branch B, S6 consumer). This page is the dated action that introduces
  it; nothing in it is a measurement of stored production content, because this stage holds no
  production corpus.

## Corpus collision scan (2026-12-03)

The scan precedes the freeze, by the hard-constraint record's method.

- **Stored section kinds.** `kind=<value>` over `.agents/`, `fixtures/`, `docs/` and
  `crates/mindcore-runtime/docs/`: `decision`, `trade-off` (grammar examples only). No stored
  section kind begins with `procedure`.
- **Stored Fact `entry_type` values.** `"entry_type"` values in fixtures and crates: `character`,
  `claim`, `fact`, `location`, `note`, `product_character`, `spec`, `t`. None begins with
  `procedure`.
- **Prose hits.** `procedure` appears only as prose in ADR pages, led by
  `2026-12-02-soft-procedure-slot.md` and its related records; no prose hit is a stored kind.
- **Stored collections.** No authority database is part of the repository; the Phase 1A fixture
  `fixtures/iteration-01/shared-collection.json` is the only stored collection and carries
  `entry_type: location` only.
- **Resolution.** No collision. The spelling `procedure` is frozen as the reserved soft-procedure
  section kind, and the scan and this resolution are recorded here.

## Frozen values

| Item | Value | Basis |
| --- | --- | --- |
| Reserved section kind | `procedure` | The grammar's `kind` vocabulary is open; no grammar or compiler change |
| `B_proc` | `1024` | Tokeniser units of one procedure's serialized frame item |
| Tokeniser | UTF-8 byte length of the serialized text (`FrameRequest.tokenizer` as `str::len`) | The delivered byte-per-token meter |
| `M1` order | hard part, then procedure part, then Mod part | SPS; no `M1` Mod part producer exists, and `RetrievalMod` edits only `M2` |
| Procedure order | document byte position, then section id; documents by entry id | SPS, reusing the L1 position order |
| Charge order | after the hard rules, before `M2` | SPS |
| Part cap | `min(B_proc, B_total − B_min_reserve − M1_hard − M0 − M_delta)` | Procedures never spend the reserve and never halt on content; the sole procedure-part refusal is `PROCEDURE_BUDGET_TOO_SMALL` before any output when the bounded oversized descriptor cannot fit `B_proc` |
| Truncation | the first procedure that does not fit and every later one are named `{"procedure": [collection, entry_id, section_id], "continue_at": <byte position>, "handle": <pinned handle>}` | L1 position-order truncation; the handle keeps an omitted procedure hydratable |
| Oversized descriptor | `{"collection": <c>, "entry_id": <e>, "section_id": <s>, "kind": "procedure", "position": <byte position>, "byte_size": <bytes>, "oversized": true, "body": null, "handle": {"collection": <c>, "entry_id": <e>, "version": <u64>, "section_id": <s>, "byte_start": <usize>, "byte_end": <usize>, "span_digest": <32 hex>}}`, emitted in `truncated[]` with the continuation position, where the first procedure alone exceeds `B_proc` | L1 oversized descriptor; the handle hydrates the section at its pinned version; the descriptor is bounded to fit `B_proc` |
| Descriptor budget refusal | `PROCEDURE_BUDGET_TOO_SMALL` before any procedure output when the oversized descriptor cannot fit `B_proc` | Sole schema-level refusal in the procedure part; the fixed descriptor shape is bounded, so this only means a `B_proc` too small to carry it |
| Exclusions | a suppressed (superseded or revoked) procedure is not loaded and is named in `suppressed[]`; an unprovable span is not loaded and is named in `unanchored[]` | RPS, CAP, SPS |
| Meter | `token_meter.m1_hard` and `token_meter.m1_proc` are reported apart | SPS |

## `B_proc` basis and re-measure

`B_proc` is a cap, not a reserve: a procedure that does not fit is named and stays hydratable, and the only schema-level refusal is `PROCEDURE_BUDGET_TOO_SMALL` when the bounded oversized descriptor itself cannot fit; otherwise
no document is refused. `1024` units holds several short procedures and leaves an `M2` on the
smallest authenticated fixtures.

No stored production corpus exists at this base, so the value is not measured on real assets; the
S12 lifecycle evaluation re-measures it (SPS risk row). Changing the value is a new dated
registration, not a code-only edit.

## Phase 1A exclusion

Phase 1A carries no `procedure` kind and no `B_proc`. Evidence at the frozen base `c3a4650`:
`fixtures/iteration-01/shared-collection.json` matches neither spelling, and the pre-gate phase-1A
statement keeps `M1` as the hard rules alone. SPS adds the procedure row to the assembly record's
slot table post-gate; this page is that dated change, and the vocabulary exists only in post-gate
code and in this page.

## Registration record

- **Date:** 2026-12-03
- **Work package:** M20, wave 2, plan `m20-soft-procedure`
- **Worktree:** `worktrees/m20-soft-procedure` (repo-relative)
- **Branch:** `feature/m20-soft-procedure`
- **Base:** `main@c3a4650`
- **Kernel constants:** `PROCEDURE_KIND` (`mindcore_spi::retrieval`) and `B_PROC`
  (`mindcore_spi::frame`) may not change without a new dated registration or a record superseding
  this page.

## Current state

The slot ships in this head: M20 lands it on `feature/m20-soft-procedure` (feature commit
`1443122` plus the Critical head-obtainability fix). Present at that head:

- `PROCEDURE_KIND` and `is_reserved_kind` (`crates/mindcore-spi/src/retrieval.rs`);
- `B_PROC`, `FrameProcedure`, `ProcedureHandle`, `MindFrame.m1_proc` and the `M1_hard` / `M1_proc`
  meter split (`crates/mindcore-spi/src/frame.rs`);
- the reader's procedure part with suppression, head and span proof, and `unanchored` naming
  (`crates/mindcore-runtime/src/spoke/frame_reader.rs`);
- the reserved-kind exclusion in the visible set (`crates/mindcore-runtime/src/frame.rs`) and in
  retrieval candidates (`crates/mindcore-sqlite/src/retrieval.rs`);
- the render order hard → procedure → evidence (`crates/mindcore-reference/src/lib.rs`).

At the frozen base `c3a4650` the `procedure` kind, `B_proc` and the procedure part do not exist;
that is the pre-implementation state this registration is measured from, not the current one.

## Invariants

- The hard `M1` part stays byte-identical to Phase 1A.
- Hard-rule overflow is the only content halt. Procedures never halt on content; the sole procedure-part refusal is the schema-level `PROCEDURE_BUDGET_TOO_SMALL` before any procedure output when the bounded oversized descriptor cannot fit `B_proc`.
- `B_proc` is charged after hard rules and before `M2`, and no procedure spends the hard reserve.
- Omitted procedures remain hydratable; unproven procedures are named in `unanchored[]`, not packed.
- Superseded/revoked procedures are named in `suppressed[]`.
- `RetrievalMod` cannot reach procedures; the visible set and retrieval channel exclude the reserved
  kind.
- No `M1` Mod part is emitted: the one shipped Mod seam, `RetrievalMod`, filters or re-orders `M2`
  and never contributes to `M1`; a `CognitiveMod` frame projection needs its own registration.

## Where it lives

- `crates/mindcore-spi/src/retrieval.rs` — `PROCEDURE_KIND` and `is_reserved_kind`, the reserved
  vocabulary membership beside `HARD_RULE_KINDS`.
- `crates/mindcore-spi/src/frame.rs` — `B_PROC`, `FrameProcedure`, `ProcedureHandle`,
  `MindFrame.m1_proc`, the `M1_hard` / `M1_proc` meter split and the packing rule.
- `crates/mindcore-runtime/src/spoke/frame_reader.rs` — procedure loading, head and span proof, and
  `unanchored` naming.
- `crates/mindcore-runtime/src/frame.rs` — the reserved-kind exclusion from the visible set.
- `crates/mindcore-sqlite/src/retrieval.rs` — the reserved-kind exclusion from `M2` candidates.
- `crates/mindcore-reference/src/lib.rs` — render order hard → procedure → evidence.
- This file — the frozen `B_proc`, the collision scan and the pre-registration.

## Change obligations

- Any change to `B_proc`, the procedure kind, the three-part `M1` or the exclusion rules is a new
  dated registration line with a new value and reason.
- Hard-part byte parity and the no-procedure-halt rule must have a regression before merge.
- Phase 1A payloads must not gain `procedure` or `B_proc`.
- A `CognitiveMod` frame projection is added only with its own producer and a new registration;
  `RetrievalMod` changes never touch `M1`.

## Registration amendment (2026-12-03)

Authorizes two M20 implementation clarifications after the first inspection round:

- The oversized first-procedure descriptor is carried in `truncated[]` with its continuation
  position (not `m1_proc`), matching the soft-procedure ADR and L1 rule.
- If the bounded descriptor cannot fit `B_proc`, assembly refuses with the schema-level
  `PROCEDURE_BUDGET_TOO_SMALL` before emitting any procedure. This is the sole exception to
  "procedures never halt".

Frozen values, the part cap and the meter are otherwise unchanged; `B_proc` stays `1024`.
