# ADR: Dual-speed recall is host policy over a declared probe — the kernel exposes no trigger, no mode and no decision-bearing host_ext

Status: proposed — no router exists to trigger, the inputs' trigger signals are Mod products or host state a Zero-Mod kernel does not produce, and the fast-path share both assume has no source
Date: 2026-12-02
Scope: Who owns the decision to call the deep path — the probe, its declared inputs, the host-side modes — what the kernel exposes and refuses for it, how the trigger rate is reported without content, and why the share both inputs assume is not a target
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-generic-core-and-consumer-boundary.md`

## Problem

Both inputs add a dual-speed read path so that the router's per-call cost is paid only on turns that need it: a deterministic probe under 2 ms with no model call decides whether to wake the router, and the remaining turns take the fast path. Input B triggers on implicit high-emotion or relationship tension — a PAD valence shift, a low lexical match against an item of the consumer's own state — on vague back-references, and on a policy mode `always_active` that Narrative nodes may set; it expects 70–85% of turns on the fast path. Input A triggers on an implicit emotion or tension shift, a low lexical similarity against such an item, vague back-references, and a host `ForceDeep`; it expects the same share.

The signals do not exist where the probe is placed. PAD values are a `CognitiveMod` product — the direction's `mod-occ-pad`, default off — and Zero-Mod has no `CognitiveMod` (`2026-12-02-zero-mod-core-kernel-boundary.md`). The state the probe would match against is one consumer's layer model, with no home in the kernel. `host_ext` is allowlisted to `correlation_id` and `timestamp` and refused the moment a key carries a decision (`2026-12-02-mind-frame-deterministic-assembly.md`); a `ForceDeep` key is exactly that. The kernel exposes no Profile parameter and no mode (`2026-12-02-host-profile-contract.md`). And the 70–85% share appears in both inputs with no source in either.

## Proposal

**The trigger is host policy.** The host shell owns the probe, the trigger set and the rates. Per turn it decides which path to call — the fast path (`assemble_mind_frame` or `recall_context`) or the deep path (`route_recall`, `2026-12-02-active-recall-router-capability.md`). The kernel exposes **no trigger**: no `DualSpeedTrigger` type, no mode, no rate, no kernel branch on a turn's shape.

**A deep read is an explicit call, never an `host_ext` key.** The host that wants the deep path calls `route_recall`; `host_ext` keeps its two non-decision keys and refuses any other by name. `ForceDeep` is not adopted as a key.

**Probe inputs are declared.** A Zero-Mod host has the query text and vector, the authorized candidate set after a fast call, the recent-turn window and the lens's text. A probe may use exactly: lexical-overlap features between the current input and the candidate set or the recent window — computable in Zero-Mod — an explicit host-side flag from the host's own state machine, and vitals **only when a `CognitiveMod` projects them**, which is then Mod output and default off. The probe reads no `mod_state`, reads no Mod vector the Mod has not projected, and calls no model.

**`always_active` is Profile policy.** "Call the deep path every turn" is a host configuration held host-side. It is never a kernel mode and never per-node kernel state; which turns a Profile forces is that Profile's content (`2026-12-02-host-profile-contract.md`).

**The trigger rate is reported without content.** The host counts deep-path calls over total turns and reports the rate and the fast-path share per run — counts only. No dialogue, envelope or directive is logged to produce the figure; content logging is the trajectory rule's and needs its consent (`2026-12-02-routing-trajectory-data-sovereignty.md`).

**The share is not a target.** The 70–85% fast-path share both inputs assume is not adopted: it has no source, and it moves with the probe and the surface. The benchmark programme record reports the measured share beside the router's ablation (`2026-12-02-router-model-selection-and-benchmark-program.md`). Both inputs give the probe a budget under 2 ms with no model call; that is the host's own budget, not a kernel acceptance row — the kernel's latency claim is the frame's assembly band.

**Position.** Post-gate, with the router. Phase 1A builds none of it, and the Stage 1 harness calls one path on purpose.

**The inputs' disagreement, named.** Input B's PAD valence shift and per-node `always_active`; Input A's `ForceDeep` and "implicit emotion or tension". Rule: the kernel adopts neither condition — both are Mod products or host state — and a Profile chooses its own; PAD reaches a probe only as a `CognitiveMod` projection.

## Alternatives considered

- **A kernel `DualSpeedTrigger` fed by `host_ext` (the inputs' architecture).** One read path. Rejected: `host_ext` is non-decision by rule and a kernel trigger is a Profile switch — the recorded leak.
- **Wake the router on PAD or host-state signals inside the kernel.** Automatic. Rejected: those are a `CognitiveMod` product and one consumer's state; Zero-Mod produces neither, and the kernel reads no `mod_state`.
- **A `ForceDeep` key on `host_ext` (Input A).** Explicit. Rejected: the allowlist is two non-decision keys; a key that changes which path runs is a decision.
- **Adopt 70–85% as a gate or target.** Matches the inputs. Rejected: unsourced in both; the measured share is reported, not asserted.
- **A probe that calls a small model.** Smarter trigger. Rejected: that is the deep path's cost paid on every turn.
- **Report the trigger rate with the turns that triggered.** Debuggable. Rejected: content logging is an egress under consent; counts answer the question the rate asks.
- **`always_active` as a kernel mode.** Configurable. Rejected: a mode the kernel reads is a Profile parameter, which the kernel does not have.
- **Build the trigger in Phase 1A.** Measured early. Rejected: there is no router to trigger, and Stage 1 runs one path on purpose so the arms differ only by the invariants.

## Acceptance criteria

- The kernel exposes no trigger type, no dual-speed mode and no `host_ext` key beyond `correlation_id` and `timestamp` (grep and static check); a request carrying a force-deep key is refused by name.
- A Zero-Mod host's probe runs from the declared inputs only; with no `CognitiveMod` loaded no vital reaches it, and no probe reads `mod_state` (grep).
- A deep read is an explicit `route_recall` call; the fast path makes zero router calls — the router capability record's zero-call row.
- The trigger rate is a count-based report; no log line or trajectory written for the rate carries envelope content.
- A host that uses dual-speed leaves `recall_context`'s wire shape and `assemble_mind_frame`'s output byte-unchanged — the same zero-call row.
- The measured fast-path share appears in the router benchmark's report as a reported row with no threshold.
- Phase 1A contains no trigger — the kernel boundary record's exclusion-list row; the Stage 1 harness calls one path per arm.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position post-gate.

## Risks

- **A host probe that triggers too rarely wastes the router; too often, it pays the router's latency on every turn.** Mitigation: the rate is a reported benchmark row; the Profile tunes its own probe.
- **Host-owned policy means three hosts diverge.** Kept: that is what a Profile is for; the kernel stays the same under all three.
- **Lexical overlap is a weak signal for implicit turns.** Stated: it is the only signal Zero-Mod has; a richer probe waits on a `CognitiveMod` projection, default off.
