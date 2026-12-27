# ADR: After the gate, M1 gains soft procedures under a reserved vocabulary and a bounded budget; hard rules keep the reserved slot and the halt
Status: implemented — sole standing record after proposed twin removal under 2026-12-26 scope pruning
Date: 2026-12-02
Related: `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-12-02-consumption-acceptance-and-evaluation.md` (rejected), `2026-11-27-layered-knowledge-retrieval.md`, `2026-11-27-canonical-knowledge-format.md`

## Problem

The product direction's algorithm formats `M1` from "active procedures", excluding the suppressed set. The assembly record narrows `M1` to applicable hard rules and says so: a soft-procedure slot is a later grammar decision, not an omission. Today a soft procedure — a "how we do X" that applies whenever X is done but is not a hard rule — is a soft Knowledge section that competes for `M2` by query match. A procedure that applies regardless of the query should not depend on the query to be present; a procedure that is not a hard rule must not halt the frame when it does not fit.

Three things are undecided and each blocks a test: how a soft procedure is identified without a grammar change; where it sits relative to the hard rules and the Mod projections in `M1`; and what happens when the soft procedures exceed their budget.

It cannot land before the gate. The layered read (S6) is what carries outlines and sections at bounded cost (`2026-11-27-layered-knowledge-retrieval.md`), and the direction excludes any procedure vocabulary from Phase 1A.

## Decision

M1 orders the hard part, procedures in document/section position, then Mod hints. Procedures have a separate B_proc budget, truncate with continuation rather than rule_overflow, and never enter ranked M2 or a RetrievalMod. Superseded, revoked and unanchored procedures are excluded and named. token_meter separates M1_hard and M1_proc, and the hard part remains byte-identical to the pre-procedure contract.

The end-to-end descriptor-only hydration and continuation evidence remains unshipped (not marked complete here) and is tracked as a follow-up issue.

### Implementation evidence

- `.agents/specs/testing/soft-procedure-slot-pre-registration.md`
- `crates/mindcore-spi/src/{retrieval.rs,frame.rs}`
- `crates/mindcore-runtime/src/spoke/frame_reader.rs`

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

## Consequences

- **A long procedure set truncates on every frame.** Mitigation: `B_proc` is measured in the introducing stage's pre-registration; truncation is named, and S8's review flow can retire stale procedures.
- **The vocabulary may collide with existing ad-hoc kinds.** Mitigation: the collision scan precedes the freeze, as for the rules.
- **The grammar may later close the `kind` set.** Then the convention moves into the compiler and this record is updated in the same change.
- **Consumers that assumed `M1` is all hard rules.** Mitigation: the hard part's position and halt are unchanged, `token_meter` splits the figures, and the read order is unchanged.
- **Three parts in one slot blur the hard guarantee.** Mitigation: the parts are ordered and separately metered, and only the first can halt.

The former proposed twin was deleted under `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`; unshipped criteria remain incomplete and are not marked done here.
