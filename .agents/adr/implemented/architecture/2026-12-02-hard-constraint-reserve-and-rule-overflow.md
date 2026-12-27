# ADR: Hard constraints are a reserved vocabulary loaded whole before ranking, and an overflow halts the frame
Status: implemented — sole standing record after proposed twin removal under 2026-12-26 scope pruning
Date: 2026-12-02
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md` (rejected), `2026-12-02-gated-knowledge-lifecycle-after-s5.md` (rejected), `2026-11-27-layered-knowledge-retrieval.md`, `2026-11-27-canonical-knowledge-format.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-action-oriented-evidence-rendering.md`

## Problem

An owner's or author's rules must reach the model whole, every time. Today nothing in the stored data marks a rule as hard: section `kind` is an open vocabulary with no reserved value (`crates/mindcore-runtime/docs/grammar.md`), metadata keys are a closed list of four with no constraint key (`crates/mindcore-runtime/src/knowledge/metadata.rs`), and `LensOutput.redlines` is prompt text used to validate proposals, not a packing input. The only packer fills memory records first and knowledge last into one byte budget and silently skips an item that does not fit (`SpiMindWorkflows::pack`, `crates/mindcore-spi/src/workflows.rs`). It reports `tokens_used` and nothing else. The nearest fail-closed behaviour, `COLLECTION_OVER_CAPACITY`, refuses a whole list above 512 live rows — the right instinct at the wrong granularity for a frame.

Without a decision three failures recur. A burst of strongly matching memory displaces a rule, because rules compete in the same budget. A rule that does not fit is cut with no signal. And a loader cannot find the rules, because no identifier exists. The obvious identifier — a new metadata key — is a grammar change: a compiler version bump and a projection rebuild for every stored document, paid before the benchmark decides whether the frame survives.

## Decision

Hard rules load whole before soft ranking into one reserve. An over-budget set returns rule_overflow and overflow_halt with the complete rules, unfit ids and budget gap, and produces no M2. Release revalidates the grant and snapshot. Retired, revoked and undecidably suppressed rules are not loaded, and recall_context’s wire shape is unchanged.

The reserve size remains request-supplied rather than a frozen kernel constant; the collision freeze and Track U fixture result remain unshipped and are not marked complete here.

### Implementation evidence

- `crates/mindcore-spi/src/frame.rs::assemble_session_releasing`
- `crates/mindcore-runtime/tests/frame_anchor_verifiers.rs`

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

## Consequences

- **Reserved spellings collide with existing ad-hoc kinds.** Mitigation: the collision scan is an acceptance criterion and precedes the freeze.
- **The `B_min_reserve` constant is too small to matter or too large to leave an `M2`.** Mitigation: its value is a pre-registration artefact measured on the dirty asset set, not chosen here.
- **`rule.waivable` names a capability no host mechanism delivers in Phase 1A.** Kept so that a waivable rule has one spelling from the start and no second one is invented later.
- **The grammar may later close the `kind` set.** Then this convention moves into the compiler and this record is updated in the same change.
- **Before S6 the admitted candidate set is the primary collection only**, so a rule in a shared collection is not loaded before the gate. Stated as a Phase 1A limit; the admitted read set is post-gate work.
- **A halted frame is not a decision input.** A host that ignores `overflow_halt` proceeds on the rules alone; the flag is named so a host cannot mistake it for a completeness note.

The former proposed twin was deleted under `.agents/adr/implemented/process/2026-12-26-v03-scope-pruning-and-adr-cleanup.md`; unshipped criteria remain incomplete and are not marked done here.
