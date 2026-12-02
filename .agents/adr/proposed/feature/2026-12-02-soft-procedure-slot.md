# ADR: After the gate, M1 gains soft procedures under a reserved vocabulary and a bounded budget; hard rules keep the reserved slot and the halt

Status: proposed — Phase 1A loads hard rules only into M1 and records the narrower scope; the procedure vocabulary, the slot budget and the migration are post-gate decisions that need S6's layered read and Branch B, and nothing of it exists
Date: 2026-12-02
Scope: The post-gate decision the assembly record defers — how a soft procedure is identified without a grammar change, where it sits in M1 beside the hard rules and the Mod projections, what happens when soft procedures exceed their budget, what they remain subject to, and how Phase 1A's M1 migrates
Related: `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-12-02-consumption-acceptance-and-evaluation.md`, `2026-11-27-layered-knowledge-retrieval.md`, `2026-11-27-canonical-knowledge-format.md`

## Problem

The product direction's algorithm formats `M1` from "active procedures", excluding the suppressed set. The assembly record narrows `M1` to applicable hard rules and says so: a soft-procedure slot is a later grammar decision, not an omission. Today a soft procedure — a "how we do X" that applies whenever X is done but is not a hard rule — is a soft Knowledge section that competes for `M2` by query match. A procedure that applies regardless of the query should not depend on the query to be present; a procedure that is not a hard rule must not halt the frame when it does not fit.

Three things are undecided and each blocks a test: how a soft procedure is identified without a grammar change; where it sits relative to the hard rules and the Mod projections in `M1`; and what happens when the soft procedures exceed their budget.

It cannot land before the gate. The layered read (S6) is what carries outlines and sections at bounded cost (`2026-11-27-layered-knowledge-retrieval.md`), and the direction excludes any procedure vocabulary from Phase 1A.

## Proposal

**A reserved soft vocabulary, by the hard rules' method.** A document section whose `kind` is `procedure` is a soft procedure; everything that is neither a hard rule nor a `procedure` section is ordinary soft content. The value sits at the knowledge layer exactly as `rule` and `rule.waivable` do — section `kind` is an open vocabulary, so no compiler changes — and it is preceded by the same corpus collision scan the hard-constraint record requires (`2026-12-02-hard-constraint-reserve-and-rule-overflow.md`). A Fact gains no soft-procedure `entry_type` here: no requirement names one, and the spelling is added when one does. A procedure carries no applicability field; scoping by scene is a grammar decision and is not made here.

**`M1` becomes three parts, in this order.** The *hard part* — every applicable live hard rule, whole, under the reserve — is unchanged from Phase 1A and keeps the halt. The *procedure part* follows: live `procedure` sections inside the admitted read set, not suppressed, anchored, in document position then section id, packed under a declared `B_proc`. The *Mod part* comes last — a `CognitiveMod`'s projection, when one runs (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`). A consumer reads the hard part exactly as it did in Phase 1A.

**Budget and overflow.** `B_proc` is a kernel constant frozen the way `B_min_reserve` is — in the pre-registration of the stage that introduces the slot — and is charged after the hard rules and before `M2`. Soft procedures that do not fit are truncated, never a halt: the layered record's L1 rule applies — position-order emission, `truncated[]` names the omitted sections with a continuation position, no document is refused, and an omitted section stays hydratable by handle. Forward progress is defined: when the first procedure alone exceeds `B_proc`, the frame emits the **oversized descriptor** — the layered record's fixed small shape, `entry_id`, `kind`, `byte_size`, `oversized: true`, the continuation position and the procedure's complete pinned handle, no body — in `truncated[]` with a continuation position past it, so later procedures are still loaded and the entry is hydratable by that handle at its pinned version. The descriptor's size is bounded by that shape — the fixed fields plus one handle — never by the entry's; the bound is frozen beside `B_proc`, the descriptor is charged to `B_proc` and must fit it, and the frozen `B_proc` is at least one descriptor's size, handle included. If a declared `B_proc` cannot hold the descriptor, the handle included, the slot answers the layered record's schema-level budget-too-small result before any procedure output; the soft-procedure reserve is unchanged — nothing is taken from the hard rules' reserve and the hard part is byte-identical. `rule_overflow` and `overflow_halt` remain the hard rules' alone.

**What a soft procedure remains subject to.** The read-path suppression and revocation rule — a superseded or revoked procedure is not loaded (`2026-12-02-read-path-supersession-and-revocation.md`); the anchor rule — an unanchored procedure is named in `unanchored[]` and not loaded (`2026-12-02-provenance-anchors-across-kmc.md`); and the admitted read set. A `RetrievalMod` never touches it: the seam is over `M2` candidates only (`2026-12-02-zero-mod-core-kernel-boundary.md`).

**What it is not.** Not a hard rule — no reserve, no halt, no `waivable`. Not a Mod projection — a procedure is authored Knowledge, not derived state. Not a Fact unless a future requirement says so.

**Migration from Phase 1A.** Phase 1A's `M1` is the hard part alone, and `token_meter` reports it as one figure. After the gate `M1` is `{ hard, procedure, mod }`, `token_meter` reports `M1_hard` and `M1_proc` separately, `completeness_flags.truncated[]` gains the procedure entries, and the slot table in the assembly record gains one row. No Phase 1A consumer changes: the hard part's position, content and halt are byte-identical, and a consumer that reads only the hard part sees what it saw. The consumer's read order is unchanged (`2026-12-02-mindframe-consumption-and-delivery-contract.md`).

**Position.** Post-gate: Branch B, after S6, recorded as an S6 consumer because the procedure part rides S6's L1 budget rule (`2026-12-02-gated-knowledge-lifecycle-after-s5.md`). Phase 1A builds none of it, and the kernel boundary's grep-able exclusion list gains the `procedure` kind.

## Alternatives considered

- **Keep `M1` = hard rules permanently.** Nothing to decide. Rejected: the direction names active procedures; a procedure that applies regardless of query has no home and depends on the query to appear.
- **Fold soft procedures into `M2` as high-weight items.** One ranking. Rejected: a weight is relative — a weak query match on a strong procedure drops it, which is the displacement the reserved slot exists to prevent for rules and unnecessary to permit for procedures.
- **Give soft procedures their own reserve.** Never dropped. Rejected: the reserve exists so a rule cannot be displaced and the frame halts when it is; a procedure may be truncated and named, which is honest and keeps the frame usable.
- **A new metadata key such as `procedure: true`.** Explicit. Rejected: metadata keys are a closed list; a grammar change with a compiler version bump and a projection rebuild — the hard-constraint record's first alternative, for the same reason.
- **Mark procedures with `tags`.** No grammar change. Rejected: `tags` are document-level and cannot mark one section.
- **Make soft procedures Mod projections.** Reuse the Mod part. Rejected: `M1`'s Mod part is derived state a Mod writes into `mod_state`; a procedure is authored Knowledge with an anchor and a version.
- **Load soft procedures in Phase 1A.** Complete the slot now. Rejected: it needs S6's outline and bounded L1 read, and the direction excludes the vocabulary from Phase 1A; the narrow reader loads rules only.
- **Scope procedures by scene through a metadata field.** Fewer per frame. Rejected: the grammar declares no such field; the same refusal the hard-constraint record makes.
- **A Fact `entry_type` for soft procedures now.** Symmetric. Rejected: no requirement names one; it is added when one does.
- **Halt on procedure overflow.** Consistent with rules. Rejected: a halt is the hard rules' guarantee; conflating them would halt every frame on a long procedure set and teach hosts to ignore the halt.
- **Truncate procedures silently.** Simpler flags. Rejected: the layered record's truncation rule exists — name what was omitted and where to continue.
- **Put the procedure part before the hard part.** Procedures first. Rejected: the hard rules own the first position under the reserve; anything ahead of them would be a Mod or a soft item displacing a rule.
- **Halt, or drop the remainder, when the first procedure is oversized.** Simple. Rejected: a procedure never halts, and with nothing emitted there is no continuation to offer; the explicit descriptor advances the continuation and keeps every later procedure reachable.

## Acceptance criteria

- The collision scan covers `procedure` before the vocabulary is frozen, and the freeze is recorded in the introducing stage's pre-registration.
- After the gate, `M1` carries the hard part byte-identical to Phase 1A, then the procedure part in document position then section id, then the Mod part.
- Procedures over `B_proc` are truncated with `truncated[]` entries and a continuation position; `rule_overflow` is never set by a procedure; no document is refused; an omitted procedure is hydratable by handle. A procedure set whose first entry exceeds `B_proc` answers the oversized descriptor — the fixed `entry_id`, `kind`, `byte_size`, `oversized` shape carrying the procedure's complete pinned handle, bounded to fit `B_proc` — and still loads the later procedures; the first hydrates from that handle alone at its pinned version; no halt, the hard rules' reserve untouched, and the hard part byte-identical.
- A superseded, revoked or unanchored procedure is not loaded and is named.
- No rule id or procedure id appears in the ranked `M2` candidate set; a `RetrievalMod` cannot reach a procedure.
- `token_meter` reports `M1_hard` and `M1_proc` separately.
- A Phase 1A consumer's read of the hard part is unchanged after the migration.
- Phase 1A contains no `procedure` kind and no `B_proc` (grep-able).
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position post-gate (S6 consumer).

## Risks

- **A long procedure set truncates on every frame.** Mitigation: `B_proc` is measured in the introducing stage's pre-registration; truncation is named, and S8's review flow can retire stale procedures.
- **The vocabulary may collide with existing ad-hoc kinds.** Mitigation: the collision scan precedes the freeze, as for the rules.
- **The grammar may later close the `kind` set.** Then the convention moves into the compiler and this record is updated in the same change.
- **Consumers that assumed `M1` is all hard rules.** Mitigation: the hard part's position and halt are unchanged, `token_meter` splits the figures, and the read order is unchanged.
- **Three parts in one slot blur the hard guarantee.** Mitigation: the parts are ordered and separately metered, and only the first can halt.
