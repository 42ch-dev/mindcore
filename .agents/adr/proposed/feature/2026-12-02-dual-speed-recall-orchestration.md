# ADR: Dual-speed recall is host policy over a declared probe — the kernel exposes no trigger, no mode and no decision-bearing host_ext
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-02
Related: `2026-12-02-active-recall-router-capability.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-routing-trajectory-data-sovereignty.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-12-02-generic-core-and-consumer-boundary.md`

## Problem

Both inputs add a dual-speed read path so that the router's per-call cost is paid only on turns that need it: a deterministic probe under 2 ms with no model call decides whether to wake the router, and the remaining turns take the fast path. Input B triggers on implicit high-emotion or relationship tension — a PAD valence shift, a low lexical match against an item of the consumer's own state — on vague back-references, and on a policy mode `always_active` that Narrative nodes may set; it expects 70–85% of turns on the fast path. Input A triggers on an implicit emotion or tension shift, a low lexical similarity against such an item, vague back-references, and a host `ForceDeep`; it expects the same share.

The signals do not exist where the probe is placed. PAD values are a `CognitiveMod` product — the direction's `mod-occ-pad`, default off — and Zero-Mod has no `CognitiveMod` (`2026-12-02-zero-mod-core-kernel-boundary.md`). The state the probe would match against is one consumer's layer model, with no home in the kernel. `host_ext` is allowlisted to `correlation_id` and `timestamp` and refused the moment a key carries a decision (`2026-12-02-mind-frame-deterministic-assembly.md`); a `ForceDeep` key is exactly that. The kernel exposes no Profile parameter and no mode (`2026-12-02-host-profile-contract.md`). And the 70–85% share appears in both inputs with no source in either.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/feature/2026-12-02-dual-speed-recall-orchestration.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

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

- The trigger rate is a count-based report; no log line or trajectory written for the rate carries envelope content.
- The measured fast-path share appears in the router benchmark's report as a reported row with no threshold.
- These rows appear in the acceptance matrix of `2026-12-02-consumption-acceptance-and-evaluation.md` with this record as owner, at position post-gate.

## Risks

- **A host probe that triggers too rarely wastes the router; too often, it pays the router's latency on every turn.** Mitigation: the rate is a reported benchmark row; the Profile tunes its own probe.
- **Host-owned policy means three hosts diverge.** Kept: that is what a Profile is for; the kernel stays the same under all three.
- **Lexical overlap is a weak signal for implicit turns.** Stated: it is the only signal Zero-Mod has; a richer probe waits on a `CognitiveMod` projection, default off.
