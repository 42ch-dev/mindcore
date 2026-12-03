# ADR: Hard constraints are a reserved vocabulary loaded whole before ranking, and an overflow halts the frame

Status: proposed — the vocabulary is a knowledge-layer convention that must be checked against the stored corpus before it is frozen, and the reserve and overflow contract is untested until the Stage 1 kernel exists
Date: 2026-12-02
Scope: How a hard constraint is recognised in stored data, which constraints are applicable, how they are loaded, the reserved budget they are loaded into, what a frame reports when they do not fit, and who may dispose of an overflow
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-gated-knowledge-lifecycle-after-s5.md`, `2026-11-27-layered-knowledge-retrieval.md`, `2026-11-27-canonical-knowledge-format.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-action-oriented-evidence-rendering.md`

## Problem

An owner's or author's rules must reach the model whole, every time. Today nothing in the stored data marks a rule as hard: section `kind` is an open vocabulary with no reserved value (`crates/mindcore-knowledge/docs/grammar.md`), metadata keys are a closed list of four with no constraint key (`crates/mindcore-knowledge/src/metadata.rs`), and `LensOutput.redlines` is prompt text used to validate proposals, not a packing input. The only packer fills memory records first and knowledge last into one byte budget and silently skips an item that does not fit (`SpiMindWorkflows::pack`, `crates/mindcore-spi/src/workflows.rs`). It reports `tokens_used` and nothing else. The nearest fail-closed behaviour, `COLLECTION_OVER_CAPACITY`, refuses a whole list above 512 live rows — the right instinct at the wrong granularity for a frame.

Without a decision three failures recur. A burst of strongly matching memory displaces a rule, because rules compete in the same budget. A rule that does not fit is cut with no signal. And a loader cannot find the rules, because no identifier exists. The obvious identifier — a new metadata key — is a grammar change: a compiler version bump and a projection rebuild for every stored document, paid before the benchmark decides whether the frame survives.

## Proposal

**Reserved vocabulary.** Three spellings identify a hard constraint, all at the knowledge layer and none in the compiler:

| Stored shape | Reserved value | Waivable |
|---|---|---|
| Document section | section `kind` = `rule` | no |
| Document section | section `kind` = `rule.waivable` | yes, by a host mechanism that does not exist in Phase 1A |
| Fact (`knowledge_entries`) | `entry_type` = `rule` | no |

The grammar leaves the `kind` set to the knowledge layer by design, and `entry_type` is an open string (`crates/mindcore-base/src/ir.rs`), so both values fit without a compiler change. Everything that is not one of these three spellings is soft content.

**A corpus collision scan precedes the freeze.** Before the vocabulary is frozen, one scan reports every section `kind` and every Fact `entry_type` that begins with `rule` across every stored collection. A collision is resolved before the freeze, either by renaming the ad-hoc spelling in the owning document or by choosing another reserved spelling; the scan report and its resolution are recorded in the Stage 1 pre-registration. Until that report exists the vocabulary is proposed, not frozen.

**Applicability in Phase 1A.** Every live item carrying a reserved spelling inside the admitted candidate set is applicable. The kernel does not scope rules by scene: the grammar declares no applicability field, and inventing one is a grammar decision. `waivable` is asset metadata: every benchmark arm sees it, the kernel never acts on it, and only the host's disposition of an overflow reads it.

**Load path.** Hard constraints are loaded whole by the narrow reader before any search runs:

- sections: the delivered S5 `sections` rows filtered by the reserved kinds (`crates/mindcore-sqlite/migrations/0005_projection.sql`), with their bytes fetched from the Git store at the pinned version and verified against the row's `span_digest`;
- Facts: live `knowledge_entries` rows whose payload carries the reserved `entry_type`.

Rules never enter the retrieval candidate set, its statistics or its top `k`, so the 512-row list bound does not apply to them. A rule is subject to the read-path suppression and revocation rule like any other item (`2026-12-02-read-path-supersession-and-revocation.md`): a retired or revoked rule is not loaded, and a rule whose suppression is undecidable is not loaded and is named under `conflict_pending`.

**Reserve order.** The frame is assembled in this order:

```text
hard  <- LoadWhole(reserved kinds, reserved entry_type, admitted set minus suppressed and revoked)
IF Tokens(hard) > B_total - B_min_reserve:
    SET rule_overflow, overflow_halt; SKIP to RELEASE with M1 = hard and nothing ranked
M0, M_delta       <- identity and revision tail
B_m2_remain       <- B_total - B_min_reserve - Tokens(M0) - Tokens(M1) - Tokens(M_delta)
M2                <- rank and greedily pack soft Knowledge and Memory candidates into B_m2_remain
RELEASE           <- one final transaction re-reads grants and snapshot; a moved one refuses, halted frame or not
```

`B_min_reserve` is kept outside the packed frame; neither hard rules nor soft content may spend it. In Phase 1A its value is frozen in the Stage 1 pre-registration. The authenticated baseline still exposes `FrameRequest.min_reserve`; hosts must pass that frozen constant, so every arm packs under the same reserve. Host tuning is a Phase 1B mechanism. The tokeniser, `B_total` and `k` are frozen in the same document.

**Overflow is explicit and halts.** When the applicable rules do not fit, the frame sets `rule_overflow = true` and `overflow_halt = true`. A halted frame carries every applicable rule whole with its token count, the flags `overflowed_rule_ids[]` (the rules that did not fit), `overflow_needed_tokens` and `overflow_budget` (the budget they had), and the watermark. It carries no `M2`: nothing was ranked or packed. `overflow_halt` tells the host that the frame is not usable for a decision. Nothing is truncated, no rule is prioritised over another, and no rule is dropped to make the rest fit. A halted frame still carries content — every applicable rule whole — so it leaves through the same release step as any content-bearing frame: step 7 of `2026-12-02-mind-frame-deterministic-assembly.md` re-verifies the grants and the snapshot before it is returned, and a revocation that lands between admission and release refuses the halted frame instead of releasing rule bodies.

**The kernel never resolves an overflow.** Disposition is the consumer's (`2026-12-02-host-profile-contract.md`); the core records no consumer's disposition verb (`2026-12-02-generic-core-and-consumer-boundary.md`). A `waivable` rule is waived by the host, never by the kernel, and never in Phase 1A.

**Nothing else consumes the reserve.** Memory items and Mod projections never take tokens from a rule, and a Mod may filter or re-order only non-hard `M2` candidates, through the kernel's one `RetrievalMod` seam (`2026-12-02-zero-mod-core-kernel-boundary.md`).

**One reserve, no hard tiers.** There is one reserve and one hard class, identified only by `rule`, `rule.waivable` and Fact `entry_type = rule`. No N-level hard-priority budget tier exists beside it: what the router inputs call their top tier is only these reserved spellings, and what they call the lower tiers are orderings of soft candidates — host-named groups and a per-call `RecallSelectionBudget` over already-authorized soft items (`2026-12-02-recall-envelope-short-id-validation.md`) — never a second reserved content class. A rule is identified by its spelling, never by a consumer's slot name.

**Authorization is admission, never frame content.** The authorized scope — `(mind_id, principal)` under live grants — decides what may be read before any read; it is not rendered into `M1` or any slot, and no tier or pack carries it. **The post-gate routed operation uses this one reserve and this overflow halt.** `route_recall` loads the hard rules through the same loader into the same reserve before any ranking; an overflow halts with `rule_overflow` and `overflow_halt` and no router is called; a route's selection covers soft candidates only, and its `directives` and `intent` never enter the reserve (`2026-12-02-active-recall-router-capability.md`, `2026-12-02-action-oriented-evidence-rendering.md`).

**`recall_context` is unchanged.** It keeps its single budget and its skip behaviour; the reserve order belongs to `assemble_mind_frame` (`2026-12-02-mind-frame-deterministic-assembly.md`).

## Alternatives considered

- **A new metadata key such as `hard: true`.** Explicit and queryable. Rejected: metadata keys are a closed list, so the key is a grammar change — a compiler version bump and a projection rebuild of every stored document, paid before Stage 1 says whether the frame survives.
- **Mark rules with `tags`.** No grammar change. Rejected: `tags` are document-level and cannot mark one section of a document.
- **Reuse `LensOutput.redlines`.** A name that already exists. Rejected: it is prompt text for proposal validation in absorb and deliberate, not a stored identifier a loader can filter on.
- **Hard constraints as high-weight ranked `M2` items.** One ranking path. Rejected: weights are relative, so a burst of strong matches still displaces a rule.
- **Truncate or prioritise rules to fit.** Always returns a usable frame. Rejected: a cut rule is a silently broken constraint, which is the failure this record exists to prevent.
- **Fail open — pack what fits and set a flag.** Keeps the call alive. Rejected: the flag does not restore the missing rule, and a host that ignores flags proceeds without it.
- **Fail with an error and return nothing.** Simplest refusal. Rejected: the host needs the rule set and the budget gap to dispose of the overflow.
- **Scene-scoped applicability through a metadata field.** Fewer rules per frame. Rejected: the grammar declares no such field; it is a compiler change and an invented vocabulary.
- **A third Fact `entry_type`, `rule.waivable`.** Symmetric with sections. Rejected: no requirement names a waivable Fact rule; the spelling is added when one does.
- **Raise the 512-row list bound so rules fit the list.** No loader. Rejected: the bound guards a list, it does not guarantee that rules are loaded first or whole.
- **`B_min_reserve` as a caller-tunable parameter in Phase 1A.** Rejected for arm comparability. The baseline `FrameRequest` field exists for source compatibility, but hosts pass the Stage 1 frozen constant; host tuning is a Phase 1B host mechanism.
- **N-level hard-priority budget tiers — the router inputs' five tiers, with a top tier holding the host's authorization scope and a consumer's named red lines and promises.** More structure. Rejected: hard content identified by a consumer's slot name is a consumer rule inside a kernel algorithm, and authorization rendered as a tier is scope as prompt content (`2026-12-02-generic-core-and-consumer-boundary.md`); the top tier is the reserved spellings only and the lower tiers order soft candidates.

## Acceptance criteria

- The collision scan report exists, with its resolution, before the vocabulary is frozen; the freeze is recorded in the Stage 1 pre-registration.
- A frame whose applicable rules exceed `B_total - B_min_reserve` returns `rule_overflow = true`, `overflow_halt = true`, every rule whole, the ids that did not fit with the budget they needed, and no `M2` — regardless of how much matching memory exists.
- A halted frame is refused at release when a grant or the snapshot moves between admission and release; no rule body leaves the kernel after that (Track U3).
- A frame whose applicable rules fit carries every rule byte-for-byte, and a rule section's bytes hash to the `span_digest` of its `sections` row.
- No rule id appears in the ranked candidate set, in any ranking statistic or in the top `k`.
- A retired or revoked rule is never loaded; a rule with an undecidable suppression sets `conflict_pending` and is not loaded.
- `recall_context` answers with byte-identical wire shape.
- Track U's reserve-and-overflow check passes 100% on the Stage 1 fixture set, which contains at least one squeeze case.
- No tier, level or second reserved class exists beside the three spellings (grep over the kernel crates); no frame slot carries an authorization scope; post-gate, a routed pack's `directives` never enter `M1` — the router capability record's hard-part parity row.

## Risks

- **Reserved spellings collide with existing ad-hoc kinds.** Mitigation: the collision scan is an acceptance criterion and precedes the freeze.
- **The `B_min_reserve` constant is too small to matter or too large to leave an `M2`.** Mitigation: its value is a pre-registration artefact measured on the dirty asset set, not chosen here.
- **`rule.waivable` names a capability no host mechanism delivers in Phase 1A.** Kept so that a waivable rule has one spelling from the start and no second one is invented later.
- **The grammar may later close the `kind` set.** Then this convention moves into the compiler and this record is updated in the same change.
- **Before S6 the admitted candidate set is the primary collection only**, so a rule in a shared collection is not loaded before the gate. Stated as a Phase 1A limit; the admitted read set is post-gate work.
- **A halted frame is not a decision input.** A host that ignores `overflow_halt` proceeds on the rules alone; the flag is named so a host cannot mistake it for a completeness note.
