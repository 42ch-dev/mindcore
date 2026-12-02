# ADR: Action-oriented rendering is consumer-side — a pure, optional reference renderer after the gate, directives as hints, the kernel never renders for a model

Status: proposed — no frame or routed pack exists to render before the kernel, the inputs put the renderer in the kernel or compile one consumer's semantics in it, and the realization-failure figure that motivates it is unverified
Date: 2026-12-02
Scope: Who renders a frame and a routed decision into prompt text; what a pure optional reference renderer emits — the three-part layout, directives as hints, the reverse grounding check — what it never compiles, and the kernel's never-renders rule
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-dual-speed-recall-orchestration.md`

## Problem

Both inputs attribute a large share of memory failures to the generator: the memory reached the context and was not used. Both answer with a rendering protocol — split the context into confirmed evidence, action-oriented directives and a tentative reading of the turn, and instruct the generator to check the tentative reading against the evidence before it replies. Input B names the parts `[Confirmed Evidence & Hard Boundaries]`, a second part titled after one consumer's relations and pending matters, and `[Tentative Intent / Thinking Brief]`, and compiles that consumer's relationship and values framework into behavioural constraints — "restraint compilation". Input A names them `[Confirmed Evidence & Hard Boundaries]`, `[Active Action Directives]` and `[Tentative Intent & Grounding Guard]`, passes the route's `USE`/`AVOID`/`CHECK` directives through, and adds the reverse check. Input A places the renderer in the workflow layer as a contract.

The kernel's rule is already recorded: "Rendering a frame into prompt text is the consumer's; the kernel never renders text for a model" (`2026-12-02-mindframe-consumption-and-delivery-contract.md`). Input B's compilation compiles consumer semantics — one consumer's framework — in core code. The failure share both cite is `[UNVERIFIED EXTERNAL]`, and the three-part names disagree.

## Proposal

**Rendering is consumer-side.** The kernel returns structures — `MindFrame` and, after the gate, the `RoutedPack` (`2026-12-02-active-recall-router-capability.md`) — slots, anchored items, the route's `intent`, `directives` and `epistemic`, and flags. The consumer turns them into prompt text for its own model, in its own format. No kernel crate's signature returns prompt text.

**A pure, optional reference renderer may ship post-gate.** A pure function over `(frame, route) → text`: no I/O, no model, no clock, deterministic, carrying no consumer's vocabulary, and shipped outside the kernel crates' contract surface as a module a consumer may call or replace. It is a shared convention, not a contract; the contract is the structure.

**The three-part layout.** The reference renderer emits, in this order:

1. **Confirmed evidence and hard boundaries.** The hard part whole — `M1` of a frame, the hard part of a `RoutedPack` — then the pack's items each with `source_id`, `quote_span` and version, placed after the consumer's read order has cleared the halt, the conflict and the flags (`2026-12-02-mindframe-consumption-and-delivery-contract.md`). A halted frame or `RoutedPack` renders this part alone.
2. **Active directives.** The route's `directives` in decision order, each tagged with the route's `epistemic`.
3. **Tentative intent and the grounding guard.** The route's `intent` when `epistemic` is `tentative`; then the reverse-check clause. An `abstain` route renders parts 2 and 3 empty, and so does a dropped route — a pack carrying `route_degrade` has no route to render.

Input A's titles are the protocol baseline; Input B's second title names one consumer's relationship model and is not adopted.

**Directives are hints, never constraints.** A directive is model output. It never enters the hard part, never touches the reserve, never halts a frame, never overrides a hard rule and is never stored. The kernel checks only its grammar (`2026-12-02-recall-envelope-short-id-validation.md`), never its meaning. Where a directive contradicts a hard rule the rule wins, and the layout says so by ordering: the hard boundaries precede the directives, and the renderer adds one line stating that precedence. `RoutedPack`'s hard part is byte-identical to `assemble_mind_frame`'s `M1`, so a route can change nothing in part 1 (`2026-12-02-active-recall-router-capability.md`).

**The reverse grounding check is a convention, not an enforcement.** Part 3 carries a fixed clause: before acting on the tentative intent, check it against the confirmed evidence and the current explicit request; where they disagree, the evidence and the request win. The clause is text in the consumer's prompt. The kernel cannot see the generator and enforces nothing at generation time; whether the generator honours the clause is a measured question (`2026-12-02-router-model-selection-and-benchmark-program.md`), not a property the renderer can claim.

**No restraint compilation.** Input B's compilation of a consumer's framework into behavioural constraints is consumer semantics; a Profile may compile its own host-side, before or instead of the reference renderer. The reference renderer compiles nothing: it emits what the frame and the route carry.

**Position.** Post-gate, with the router. Phase 1A consumes the frame in-process and the harness renders its own; no renderer exists before the gate.

## Alternatives considered

- **An `EvidenceGroundedRenderer` as a kernel or workflow contract (Input A).** One renderer for all. Rejected: rendering is the consumer's by record; the determinism guarantee covers the structure and nothing a consumer does with it.
- **Restraint compilation in the renderer (Input B).** Richer directives. Rejected: it compiles one consumer's relationship and values framework in core code — a consumer verb in a core algorithm, which the generic-core record bans (`2026-12-02-generic-core-and-consumer-boundary.md`).
- **Make directives constraints — rank them into `M1`.** Enforced. Rejected: `M1` is the reserved hard-rule slot; model text there is the displacement the reserve exists to prevent (`2026-12-02-hard-constraint-reserve-and-rule-overflow.md`), and a halt on a directive would halt on a model's guess.
- **Enforce the reverse check in the kernel.** Guaranteed. Rejected: the kernel cannot see generation; an enforcement it cannot perform is a promise it cannot keep.
- **No reference renderer at all.** Purest boundary. Rejected: three consumers would write three divergent layouts for the same structure; a pure, optional one is the cheapest shared convention and costs the kernel nothing.
- **Input B's section titles.** Matches its source. Rejected: the second title names one consumer's relationship model; Input A's are consumer-free.
- **Render in Phase 1A.** Uniform from day one. Rejected: Stage 1 runs in-process and the harness renders what it needs; a renderer is one more surface the experiment does not use.
- **Put the tentative intent before the directives.** Reading order. Rejected: the generator should meet the evidence and the action hints before the speculation the guard clause qualifies.

## Acceptance criteria

- No kernel crate's signature returns prompt text (static check); `MindFrame` and `RoutedPack` carry no rendered text.
- The reference renderer is pure: the same input yields byte-identical text in two processes; it performs no I/O and calls no provider.
- The emitted order is confirmed evidence and hard boundaries, then directives, then tentative intent and the guard; an `abstain` route leaves the last two parts empty, a dropped route (`route_degrade` set) likewise, and a halted frame or `RoutedPack` renders part 1 alone.
- A directive never enters `M1` or the reserve, and no route touches `rule_overflow`, `overflow_halt` or the hard part — the router capability record's `Hard-part parity` row and its `Zero router calls, by construction and on overflow` row; this record adds no row of its own for it.
- The renderer's output names no consumer and compiles nothing beyond what the frame and the route carry (the anti-corruption grep over its module).
- Phase 1A contains no renderer — the kernel boundary record's exclusion-list row.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position post-gate.

## Risks

- **A reference renderer becomes the de-facto contract.** Mitigation: it is stated optional and shipped outside the kernel contract surface; the contract is the structure, and the acceptance row checks the kernel's signatures, not the renderer's text.
- **Directives as hints may be ignored.** Kept: that is the design — a hint that could override a rule would be a constraint, and constraints are the owner's.
- **The realization improvement is unmeasured.** Stated: the failure share the inputs cite is unverified; whether the layout moves it is a benchmark row, run after the gate.
