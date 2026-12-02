# ADR: A write-path delta sensor proposes through absorb — verbatim quote_span, lens, policy hook and review — never a fifth write boundary

Status: proposed — no sensor task kind exists, the term and scope its corrections need are the Phase 1B validity row, and both inputs place it as a write channel the production record forbids
Date: 2026-12-02
Scope: What a write-path delta sensor is — a proposal source inside `absorb`, not a trait, a channel or a state — what it reads and outputs, the verbatim `quote_span` rule, the delivered chain its proposals ride, where scope and term live, and why reasoning text is never a record
Related: `2026-12-02-knowledge-production-and-admission.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-provenance-anchors-across-kmc.md`, `2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-production-hardening-and-data-control.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-end-to-end-knowledge-lifecycle.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-11-21-absorb-decision-log.md`

## Problem

Both inputs want the write path to notice, cheaply and at once, when a turn changes the mind's state — a boundary reversed, a commitment changed, a pending matter closed — and to correct the stale snapshot without waiting for a slow consolidator. Input B adds a "synchronous write channel" for that, writes corrections carrying `supersedes_id`, `epistemic_status`, `situational_scope` and a TTL, and refuses anything marked as single-turn reasoning. Input A specifies a `DeltaSensor` trait whose outputs must carry a verbatim `quote_span`, with discrete tags and integer strengths, and a Rust substring check of the span.

Every placement is decided against already. Exactly four write boundaries exist and no fifth (`2026-12-02-knowledge-production-and-admission.md`). The backward pointer `supersedes_id` is rejected; the Memory instance of supersession, revocation and term is the Phase 1B validity row (`2026-12-02-read-path-supersession-and-revocation.md`, `2026-12-02-production-hardening-and-data-control.md`). A Mod proposes and the host submits. And `absorb` already runs the chain a sensor needs: capture → one bounded authorized evidence page → the `Reasoner` under `CognitiveTaskKind::Absorb` → `lens.validate_proposal` → `policy_hook.evaluate_settlement` → the Memory boundary's `capture` and `review`; without a reasoner every fresh candidate stays pending, and the run's decision is jouralled (`crates/mindcore-spi/src/workflows.rs`, `2026-11-21-absorb-decision-log.md`). The layer-model nouns the inputs sense have no home in the kernel.

Without a decision the sensor becomes a second writer, a correction bypasses review, and the kernel grows a state taxonomy beside the candidate it already has.

## Proposal

**The delta sensor is a proposal source inside `absorb`, realized as a task kind.** Input A's `DeltaSensor` will be a new `CognitiveTaskKind::Delta` on the `Reasoner` leg `absorb` already runs — not a second provider trait, not a channel, and not a state. `absorb` runs the kind over its capture page when the host enables it; a host that wants a cheaper model behind it dispatches on `task_kind` inside one `Reasoner`, as `PromptReasoner`'s closure already may.

**What it reads and outputs.** It reads only the capture's bounded authorized page and the recent window the request carries — admitted content, never widened. It returns one structured proposal: whether the capture carries a state change, and for each, a `quote_span` that occurs **verbatim** in this capture's bytes, a discrete tag with an integer strength, and the record it would replace named as an `update` decision names it. A model never emits a continuous value: strengths are integers and any continuous quantity is a deterministic operator's, the `CognitiveMod` rule (`2026-12-02-mod-lifecycle-and-data-sovereignty.md`). The host's state — what a consumer calls its overrides and its pending matters — reaches the page as ordinary anchored records the host wrote through a boundary; the kernel names none of it.

**The span is kernel-checked.** A deterministic substring check in Rust: a span not present verbatim in the captured bytes refuses the proposal by name — the `InvalidReasonerOutput` class, no partial, no retry. Anchors are the provenance record's shape (`2026-12-02-provenance-anchors-across-kmc.md`); an anchored write is already the boundary's rule.

**Then the delivered chain, unchanged.** A validated proposal is a `ProposalDraft::Absorb` handed to `lens.validate_proposal` and then `policy_hook.evaluate_settlement` — `AutoSettle`, `RequireHumanReview` or `Reject`; `DefaultPolicy` holds it for review. It reaches storage only as the Memory boundary's `capture` and `review`. The sensor writes nothing itself, ever.

**No synchronous bypass.** There is no delta write channel and the frame is never held open for a correction. A confirmed correction is a live memory record with its revision, visible on the next frame assembled after release re-verification and absent from one released before — the stream rule the production record already states.

**Scope and term are Phase 1B.** A situational scope and a TTL are the validity row: `expires_at` set by the write boundary from a request-declared term, `revoked_at` and `superseded_by` set only by the store's own operations, read by the candidate predicate (`2026-12-02-production-hardening-and-data-control.md`). Before Phase 1B a sensor-proposed correction that passes review is an unbounded memory record. Input B's `epistemic_status` and `tentative_inference` are **not kernel states**: a tentative proposal is a candidate left pending by the policy hook until a human or the host confirms it; a confirmed one is a live record. How tentative a lens lets a proposal be is the lens's and the policy hook's call, expressed through the delivered `validate_proposal` and `PolicyDecision` — never an enum on a row.

**Reasoning text is never a record.** A single turn's routing `intent`, a reasoner's reasoning text and the sensor's own rationale are not records and no write path carries them: what enters storage is a proposal with an anchor, a decision and a receipt. The self-excitation the inputs name — one turn's inference becoming the next turn's fact — is prevented by there being no path, not by a flag on one. The acceptance row for it is the production record's (`2026-12-02-knowledge-production-and-admission.md`).

**Position.** The task kind and its prompt are post-gate, with the Mod loader, because the signals it senses are `CognitiveMod` projections; the term is Phase 1B. Phase 1A builds nothing of it.

**The inputs' disagreement, named.** Input B: a synchronous channel, a backward pointer and kernel epistemic states. Input A: an anchored proposal with a verbatim span. Rule: Input A's shape wins; Input B's channel, pointer and states are rejected for the reasons above. Input A's separate trait loses to the task kind because the chain it would need already exists once.

## Alternatives considered

- **A fifth write boundary — a synchronous delta channel (Input B).** Immediate corrections. Rejected: four boundaries and no fifth is the production record's rule; a fifth is an unattributed author beside the review.
- **A separate `DeltaSensor` provider trait (Input A).** Its own model. Rejected: the sensor classifies the same authorized page `absorb` already reasons over; a second trait duplicates the `Reasoner` shape and must re-wire validation, lens and policy that exist once, and a host already can dispatch by `task_kind` behind one `Reasoner`.
- **Trust the model's `quote_span`.** Less code. Rejected: the delivered rule is that the workflow validates every id and span itself; an unverified span is an anchor that anchors nothing.
- **Kernel `epistemic_status` values — `tentative_inference`, a scoped inference (Input B).** Explicit doubt. Rejected: a candidate is already pending until reviewed; a second taxonomy on the row drifts from the candidate the review rewrites.
- **`supersedes_id` on the correction (Input B).** Direct. Rejected: the forward marker is delivered and the backward pointer is rejected; the Memory instance is the validity row.
- **Hold the frame open until the correction lands.** Fresh frame. Rejected: the release transaction is the last check a frame makes; a write after release is on the next frame by the one-in-flight bound.
- **Float strengths from the model (Input B's emotion signal).** Finer. Rejected (Input A): discrete tags only; a continuous value is a deterministic operator's product, and a model emitting one is the "psychological float" both inputs forbid.
- **A kernel flag refusing single-turn reasoning writes.** A guard. Rejected: no path stores reasoning text today; a flag guards a door that does not exist and invites someone to add the door.
- **Build it in Phase 1A.** Early. Rejected: no `CognitiveMod`, no state to sense; it thickens the layer under test.

## Acceptance criteria

- No `DeltaSensor` write path exists beside the four boundaries, and no `supersedes_id` and no `epistemic_status` value appears in any kernel signature, row or enum (grep); the four-boundaries audit itself is the production record's row.
- A proposal whose `quote_span` is not verbatim in the captured bytes is refused by name and stores nothing.
- A validated proposal reaches `lens.validate_proposal` and then `policy_hook.evaluate_settlement`; under `DefaultPolicy` it stays pending and no review write is made; no sensor output reaches storage except through `capture` and `review`, with a receipt.
- A strength that is not an integer is refused; no continuous value appears in a proposal.
- Before Phase 1B a reviewed sensor correction has no validity row; after it, `expires_at` is set only by the boundary from the declared term and a payload sets no marker.
- A frame released before the review lands does not carry the correction; the next frame does.
- Phase 1A contains no `Delta` task kind — the kernel boundary record's exclusion-list row.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position post-gate, with the term at Phase 1B.

## Risks

- **A second task kind per capture doubles reasoner calls on the write path.** Mitigation: the host enables the kind per capture; when it runs is host policy, the same class as the read-side trigger.
- **A verbatim span proves provenance, not judgement.** Kept: the lens and the policy hook are the review; the anchor makes the claim checkable, the review decides whether to believe it.
- **Before Phase 1B an early correction is unbounded.** Stated: the term is a Phase 1B member; a deployment that enables the sensor before it accepts unbounded corrections.
- **Dispatching two task kinds behind one `Reasoner` hides which model served which.** Mitigation: the serving identity is the provider's to declare and the receipt's to record; a host that splits models does so in the closure it can already see.
