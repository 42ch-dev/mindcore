# ADR: Action-oriented rendering is consumer-side — a pure, optional reference renderer, directives as hints, the kernel structures rather than renders

Status: implemented — a pure optional reference renderer ships outside the kernel contract, and frame/routed-pack structures carry no rendered text
Date: 2026-12-02
Scope: Who renders a frame and a routed decision into prompt text; what the pure optional reference renderer emits; what it never compiles; and the kernel's structure-only boundary
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-dual-speed-recall-orchestration.md`

## Problem

Both inputs attribute a large share of memory failures to the generator: the memory reached the context and was not used. Both answer with a rendering protocol — split the context into confirmed evidence, action-oriented directives and a tentative reading of the turn, and instruct the generator to check the tentative reading against the evidence before it replies. Input B names the parts `[Confirmed Evidence & Hard Boundaries]`, a second part titled after one consumer's relations and pending matters, and `[Tentative Intent / Thinking Brief]`, and compiles that consumer's relationship and values framework into behavioural constraints — "restraint compilation". Input A names them `[Confirmed Evidence & Hard Boundaries]`, `[Active Action Directives]` and `[Tentative Intent / Thinking Brief]` without compiling consumer semantics.

The kernel's rule is already recorded: rendering a frame into prompt text is the consumer's responsibility. Input B's compilation compiles consumer semantics in core code. The failure share both cite is `[UNVERIFIED EXTERNAL]`, and the three-part names disagree.

## Decision

The kernel returns structures — `MindFrame` and `RoutedPack` — with slots, anchored items, route intent, directives, epistemic state and flags. `MindFrame` and `RoutedPack` carry no rendered text, and no kernel frame/pack API returns a rendered prompt. Other workflow-specific prompt construction is outside this rendering decision. The consumer turns the structures into prompt text for its own model, in its own format.

A pure, optional reference renderer ships outside the kernel contract surface as `mindcore-reference`::{`render`, `render_pack`}. It is a function over `(frame, route) → text`: no I/O, no model, no clock, deterministic, carrying no consumer's vocabulary. It is a shared convention, not a contract; the contract is the structure.

The reference renderer emits three parts in this order:

1. **Confirmed evidence and hard boundaries.** The hard part whole — `M1` of a frame, the hard part of a `RoutedPack` — then the pack's items each with `source_id`, `quote_span` and version, after the consumer's read order has cleared the halt, conflict and flags. A halted frame or `RoutedPack` renders this part alone.
2. **Active directives.** The route's `directives` in decision order, each tagged with the route's `epistemic`.
3. **Tentative intent and the grounding guard.** The route's `intent` when `epistemic` is `tentative`; then the reverse-check clause. An `abstain` route renders parts 2 and 3 empty, and so does a dropped route — a pack carrying `route_degrade` has no route to render.

Input A's titles are the protocol baseline; Input B's second title names one consumer's relationship model and is not adopted.

Directives are hints, never constraints. A directive never enters the hard part, touches the reserve, halts a frame, overrides a hard rule or is stored. The kernel checks only its grammar, never its meaning. Where a directive contradicts a hard rule the rule wins, and the layout says so by ordering: the hard boundaries precede the directives, and the renderer adds one line stating that precedence. `RoutedPack`'s hard part is byte-identical to `assemble_mind_frame`'s `M1`, so a route can change nothing in part 1.

The reverse grounding check is a convention, not an enforcement. Part 3 carries a fixed clause: before acting on the tentative intent, check it against the confirmed evidence and the current explicit request; where they disagree, the evidence and the request win. The clause is text in the consumer's prompt. The kernel cannot see the generator and enforces nothing at generation time; whether the generator honours the clause is a measured question, not a property the renderer claims.

No restraint compilation occurs. A Profile may compile its own framework host-side, before or instead of the reference renderer. The reference renderer compiles nothing: it emits what the frame and route carry.

The renderer ships with the post-gate router path. Under `I-000254`, `crates/mindcore-reference/src/lib.rs` reports truthful `anchor_status` (`present` or `unavailable`) for rendered items. Its realization improvement remains unmeasured; this decision promises deterministic structure and rendering, not a measured utility lift.

## Alternatives considered

- **An `EvidenceGroundedRenderer` as a kernel or workflow contract (Input A).** One renderer for all. Rejected: rendering is the consumer's; the determinism guarantee covers the structure and nothing a consumer does with it.
- **Restraint compilation in the renderer (Input B).** Richer directives. Rejected: it compiles one consumer's framework in core code — a consumer verb in a core algorithm, which the generic-core record bans.
- **Make directives constraints — rank them into `M1`.** Enforced. Rejected: model text in the reserved hard-rule slot is the displacement the reserve prevents, and a halt on a directive halts on a model's guess.
- **Enforce the reverse check in the kernel.** Guaranteed. Rejected: the kernel cannot see generation; an enforcement it cannot perform is a promise it cannot keep.
- **No reference renderer at all.** Purest boundary. Rejected: three consumers would write three divergent layouts for the same structure; a pure, optional one is the cheapest shared convention and costs the kernel nothing.
- **Input B's section titles.** Matches its source. Rejected: the second title names one consumer's relationship model; Input A's are consumer-free.
- **Render in Phase 1A.** Uniform from day one. Rejected: Stage 1 runs in-process and the harness renders what it needs; a renderer is one more surface the experiment does not use.
- **Put the tentative intent before the directives.** Reading order. Rejected: the generator should meet the evidence and action hints before the speculation the guard clause qualifies.

## Consequences

- A reference renderer can become the de-facto contract. It is optional and shipped outside the kernel contract surface; the structure is the contract, and the boundary check covers frame/pack rendering rather than unrelated workflow prompts.
- Directives may be ignored. Kept: a hint that could override a rule would be a constraint, and constraints are the owner's.
- The realization improvement is unmeasured. The failure share in the inputs is unverified; whether the layout moves it is a benchmark question, not a renderer property.
