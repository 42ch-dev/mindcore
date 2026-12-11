# ADR: An active recall router is an optional provider capability behind a new workflow operation — never a frame stage, never the Phase 1A RetrievalMod
Status: proposed — the delivered subset is recorded in the same-name implemented record; unfinished acceptance remains here
Date: 2026-12-02
Related: `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-hard-constraint-reserve-and-rule-overflow.md`, `2026-12-02-mindframe-consumption-and-delivery-contract.md`, `2026-12-02-mod-lifecycle-and-data-sovereignty.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-egress-policy-and-late-result-revocation.md`, `2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`, `2026-12-02-recall-envelope-short-id-validation.md`, `2026-12-02-dual-speed-recall-orchestration.md`, `2026-12-02-router-model-selection-and-benchmark-program.md`, `2026-11-20-spi-capability-boundary.md`

## Problem

Two supporting inputs propose a model-backed router that reads a compact envelope and selects, among retrieved candidates and host state, what the main model should see. Both place it on a three-crate layout that never existed — the workspace declares eight crates and neither named one is among them — and both let its result flow into an "enhanced MindFrame" that `assemble_mind_frame` produces. Both say that when the router is absent, fails or times out, the system falls back to the deterministic frame "seamlessly".

Every one of those placements is already decided against. `assemble_mind_frame` is zero-provider: it calls no `Reasoner` and no `Embedder`, and its one Mod seam is a pure `RetrievalMod` that calls no model (`2026-12-02-mind-frame-deterministic-assembly.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`). "Every degrade is a flag; there is no silent degrade" is the consumer contract (`2026-12-02-mindframe-consumption-and-delivery-contract.md`). `MindWorkflows` signatures are pinned, so any new capability is an SPI revision (`2026-11-20-spi-capability-boundary.md`). The nearest delivered seam is the `Reasoner` over the admitted page with `CognitiveTaskKind::Rerank`: `reasoner_permutation` may only reorder that page and propagates `InvalidReasonerOutput` — it never widens and never downgrades (`crates/mindcore-spi/src/workflows.rs`).

Without a decision the router enters the frame as a stage, the frame stops being zero-provider, U5's determinism claim stops being true, and a dropped route is invisible to the host that asked for it — or it rides the served `recall_context` path, where hard rules have no reserve and a routed result could not carry the frame's `M1`.

## Proposal

The standing decision and implementation evidence for the delivered subset are in
`../../implemented/architecture/2026-12-02-active-recall-router-capability.md`. That record is authoritative for what runs now. This record retains only the unfinished proposal and acceptance below.

## Alternatives considered

- **A stage inside `assemble_mind_frame` (both inputs).** One path. Rejected: the frame is zero-provider by invariant 5; a model call inside it breaks the 15 ms assembly band and U5's byte parity, and "keep the optional reasoner rerank on the frame" is already rejected.
- **A model-backed `RetrievalMod` on the existing seam.** No new trait. Rejected: the seam is pure and calls no model; its sub-list check assumes a deterministic function, and the Mod lifecycle record refuses a model call on the zero-provider path.
- **A fourth `CognitiveTaskKind` on the existing `Reasoner`.** Reuse. Rejected: a host that configured a `Reasoner` for the rerank and verdict legs would get routing from the same provider, at a different cost and latency class, and the router needs its own capability advertisement and deadline (`2026-12-02-recall-envelope-short-id-validation.md`); a separate trait lets the host inject a different model.
- **A dedicated parameter on the new operation instead of `MindCapabilities`.** Tighter. Rejected: `MindCapabilities` is the one bundle capabilities enter through; a second injection convention is the thing the SPI record exists to prevent, and the frame's isolation comes from taking no `caps` at all.
- **Wire the router into `recall_context`.** No new operation. Rejected: `recall_context` is frozen as shipped and is a served tool; routing would change its behaviour and its contract.
- **Build `route_recall` on the delivered `recall_context` path.** Reuse the served read. Rejected: that path has one budget and no reserve — hard rules would compete with soft items and with the router's selections, so the routed hard part could not equal `M1` and the frame's halt could not be reproduced; the served operation's contract is frozen besides.
- **Silent fallback to the deterministic frame (both inputs).** Invisible to the caller. Rejected: the recorded rule is an explicit degrade; a host whose deep read was dropped must find out.
- **Refuse on any router failure.** Simplest. Rejected: the pack — hard part and soft candidates — is correct without the route; refusing throws it away and tells the host nothing it can use.
- **Refuse a route discarded under an older `egress_rev` with an error.** Loud. Rejected: a discard is a route dropped for a named cause, and the pack — hard part and soft candidates — is correct without the route; the caller is answered the un-routed pack with `route_degrade: egress_revoked`, the same explicit degrade as any other dropped route (`2026-12-02-egress-policy-and-late-result-revocation.md`).
- **Salvage the valid part of a partly invalid route.** More recall. Rejected: a decision with one fabricated id is a decision whose judgement is unreliable; keeping the rest is a partial success by another name.
- **A router absent from `MindCapabilities` degrades with a flag instead of refusing.** Symmetric with the rerank leg. Rejected: `recall_context` is a default path that tolerates a missing `Reasoner`; `route_recall` is the deep path a host calls on purpose, and a deployment that cannot serve it must say so.
- **The router as a Mod in the per-Mind manifest.** One lifecycle. Rejected: it holds no `mod_state`; it is injected per call like `Reasoner`, and only its ablation state is the Mod lifecycle's.
- **No serving identity on the router, or one keyed on a profile.** Less surface; or version pinning by `profile_id` (Input A). Rejected: an ablation state and a pre-registration both have to name the exact router they measured — provider, model, version and the contract it was prompted under — and a profile key is a consumer identifier the kernel would read.
- **Build it in Phase 1A.** Ready at the gate. Rejected: it is none of the four Phase 1A contents; it thickens the layer under test, and in Zero-Mod the envelope's main signals are absent by construction.
- **Input A freezes the trait before the settlement facilities; Input B places the router last, on evidence.** The inputs disagree on order. Resolved: the trait is designed now and built only after the gate, on the probe's evidence; no calendar is adopted.

## Acceptance criteria

- No default configuration installs a router; the Phase 1A build contains no router trait, no `route_recall` and no `Route` task kind, and the router is in no Stage 1 arm — the kernel boundary record's exclusion-list row.
- The router's ablation state is *not yet ablated* on every surface until a dated corpus action records its measured increment; it is in no default pack before that, and a change to any `RouterIdentity` field returns it to *not yet ablated* on every surface.
- From Phase 1B a route under an older `egress_rev` is discarded at release and answered as the un-routed pack with `route_degrade: egress_revoked` — hard-part parity and no router output; the discard and its count are the egress record's row.

## Risks

- **Two callers of the frame's assembly substrate.** Mitigation: the substrate is the pure part the assembly record already splits from its provider legs; `assemble_mind_frame` takes no `MindCapabilities`, so a router configured for `route_recall` is unreachable from the frame, and the counting double and the hard-part parity row are acceptance criteria.
- **The trait is an SPI revision.** The implemented capability-boundary record is edited in place when it lands, never before; the generic-core record's seam-signature check gains `ActiveRecallRouter`.
- **In Zero-Mod the envelope's state and vital signals are empty**, so the router may help only once a `CognitiveMod` projects them. Stated: the probe measures the Zero-Mod case first and reports it; a router that needs state it does not have is a finding, not a defect.
- **Latency.** Input B reports the paper's per-call range; Input A targets lower figures. This record adopts neither number: router latency is a reported benchmark row measured on the deployment's hardware (`2026-12-02-router-model-selection-and-benchmark-program.md`), never an acceptance bound here.
- **A dropped route costs the host a deep-read turn.** Kept: the pack is still served and the flag is named; whether to retry is the host's trigger policy (`2026-12-02-dual-speed-recall-orchestration.md`).
- **The contract digest re-ablates the router on every prompt, schema or validator edit.** Kept: a router measured under one contract is not the router served under another; the alternative is an ablation that silently outlives its contract.
- **Hard-part parity is a byte-equality claim across two operations.** Mitigation: both run the same loader under the same reserve constant and the same `now`; the benchmark programme record asserts the parity as a row on every probe.
